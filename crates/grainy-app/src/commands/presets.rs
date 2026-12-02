//! Presets: the preset tree's data, applying a preset to the open photo, saving the current edit as a preset,
//! importing presets from `.json`, `.xmp` and `.lrtemplate` files (with the review box and its test develop),
//! exporting and deleting them.
//!
//! Ports luma/app.py `refresh_presets` (`all_presets`), `apply_preset`, `save_preset` and luma/manager.py
//! `import_preset`, `export_preset`, `delete_preset`. The tree itself is drawn by [`crate::panels::presets`], the
//! boxes by [`crate::dialogs::preset_review`].
//!
//! The presets live in the library's catalogue (`presets` table, `grainy_catalog::Catalog::{save_preset,
//! save_adobe_preset, presets, delete_preset}`); a session or a read-only library has no catalogue of its own
//! and keeps its presets in memory for as long as the window is open. All catalogue work runs as jobs on a
//! second connection ([`Store`]); the functions below the commands take a [`Store`] so tests run them without a
//! window.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use grainy_catalog::Catalog;
use grainy_core::{defaults, normalized, Settings};
use grainy_service::edits::{preset_includes, preset_settings, Fitting, PRESET_LOCALS};
use grainy_service::LensMismatch;
use serde_json::{json, Map, Value};

use super::{always, photo_open, Command, Invocation};
use crate::context::AppContext;
use crate::dialogs::preset_review::{self, FileWait, NamePrompt, PresetDelete, PresetReview};
use crate::document::Document;
use crate::text::tr;

pub const COMMANDS: &[Command] = &[
    Command { id: "presets.save", label: "현재 보정을 프리셋으로 저장", enabled: can_save, run: save },
    Command { id: "presets.import", label: "프리셋 파일 가져오기", enabled: idle, run: import },
    Command { id: "presets.export", label: "프리셋 파일 내보내기", enabled: always, run: export },
    Command { id: "presets.delete", label: "사용자 프리셋 삭제", enabled: idle, run: delete },
];

/// The Adobe source record inside an Adobe preset (`adobe_preset.KEY`).
pub const KEY: &str = grainy_adobe::preset::KEY;

/// The keys a preset never takes from its own values: the photo's composition (`apply_preset`).
pub const GEOMETRY: [&str; 4] = ["crop", "rotation", "straighten", "flip"];

/// Python truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn can_save(cx: &AppContext) -> bool {
    photo_open(cx) && idle(cx)
}

fn idle(cx: &AppContext) -> bool {
    !cx.jobs.running("preset")
}

// ---- the preset list --------------------------------------------------------------------------------------------

/// Port of `engine.PRESETS`: Grainy's built-in presets as values over the defaults, in the oracle's order.
fn built_in_values() -> Vec<(&'static str, Value)> {
    vec![
        ("원본의 색", json!({})),
        (
            "Soft daylight",
            json!({"exposure": 0.15, "contrast": -12, "highlights": -22, "shadows": 18, "temperature": 4, "saturation": -6}),
        ),
        (
            "Amber film",
            json!({"temperature": 16, "tint": 4, "contrast": 12, "highlights": -28, "shadows": 12, "saturation": -14,
                   "grain": 12, "vignette": 12}),
        ),
        ("Silver / B&W", json!({"monochrome": true, "contrast": 24, "highlights": -15, "shadows": 10, "grain": 16})),
        (
            "Crisp landscape",
            json!({"contrast": 15, "vibrance": 22, "highlights": -24, "shadows": 22, "clarity": 22, "sharpen": 25}),
        ),
        ("Quiet blue", json!({"temperature": -13, "saturation": -16, "contrast": -6, "shadows": 20, "blacks": 8})),
    ]
}

/// The built-in presets as `refresh_presets` makes them: `normalized({'tone_version': ..., **values})`.
pub fn built_in() -> &'static [(String, Value)] {
    static LIST: std::sync::OnceLock<Vec<(String, Value)>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        let tone = defaults().value("tone_version").clone();
        built_in_values()
            .into_iter()
            .map(|(name, values)| {
                let mut map = Map::new();
                map.insert("tone_version".into(), tone.clone());
                if let Value::Object(v) = values {
                    map.extend(v);
                }
                (name.to_owned(), Value::Object(normalized(&map).0))
            })
            .collect()
    })
}

/// Port of `all_presets` in `refresh_presets`: the built-in presets, then the catalogue's (a user preset named
/// like a built-in one takes its place in the list, as a Python dict merge does).
pub fn all_presets(user: &[(String, Value)]) -> Vec<(String, Value)> {
    preset_rows(user).into_iter().cloned().collect()
}

/// Preserve catalog overrides and order while borrowing the potentially large profile records.
pub(crate) fn preset_rows(user: &[(String, Value)]) -> Vec<&(String, Value)> {
    let mut rows: Vec<_> = built_in().iter().map(|row| user.iter().find(|u| u.0 == row.0).unwrap_or(row)).collect();
    rows.extend(user.iter().filter(|u| !built_in().iter().any(|b| b.0 == u.0)));
    rows
}

// ---- where the presets are kept ---------------------------------------------------------------------------------

/// Where user presets are stored: a catalogue, or memory. One lives for the length of one job.
#[allow(clippy::large_enum_variant)]
pub enum Store {
    /// The library's catalogue.
    Catalog(Catalog),
    /// A session's presets, in the order of `Catalog.presets` (by name).
    Memory(Vec<(String, Value)>),
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Store {
    /// The store of a library folder (`None`: the in-memory presets given).
    pub fn open(folder: Option<&Path>, memory: &[(String, Value)]) -> Result<Self, String> {
        match folder {
            Some(folder) => Ok(Self::Catalog(Catalog::new(folder).map_err(text)?)),
            None => Ok(Self::Memory(memory.to_vec())),
        }
    }

    /// Port of `Catalog.presets`: name and stored value, by name.
    pub fn list(&self) -> Result<Vec<(String, Value)>, String> {
        match self {
            Self::Catalog(catalog) => {
                let value = catalog.presets().map_err(text)?;
                Ok(value
                    .as_object()
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                    .unwrap_or_default())
            }
            Self::Memory(list) => Ok(list.clone()),
        }
    }

    /// Port of `Catalog.save_preset`: the settings normalized, the photo's geometry reset to the defaults.
    pub fn save(&mut self, name: &str, settings: &Settings) -> Result<(), String> {
        match self {
            Self::Catalog(catalog) => catalog.save_preset(name, settings).map_err(text),
            Self::Memory(list) => {
                let mut value = normalized(&settings.0);
                let base = defaults();
                for key in GEOMETRY {
                    value.set(key, base.value(key).clone());
                }
                memory_put(list, name, Value::Object(value.0));
                Ok(())
            }
        }
    }

    /// Port of `Catalog.save_adobe_preset`: the translated settings with the Adobe source record kept.
    pub fn save_adobe(&mut self, name: &str, preset: &Map<String, Value>) -> Result<(), String> {
        match self {
            Self::Catalog(catalog) => catalog
                .save_adobe_preset(name, &Value::Object(preset.clone()), |record| {
                    translated(record).map_err(grainy_catalog::Error::Invalid)
                })
                .map_err(text),
            Self::Memory(list) => {
                let record = preset.get(KEY).ok_or("missing Adobe preset source")?;
                let mut value = translated(record)?["settings"].as_object().cloned().unwrap_or_default();
                value.insert(KEY.into(), record.clone());
                memory_put(list, name, Value::Object(value));
                Ok(())
            }
        }
    }

    /// Check the row and write in the same transaction. A collision returns the
    /// current row for the replacement dialog, including if a second writer changed it.
    fn save_checked(
        &mut self,
        name: &str,
        settings: &Settings,
        expected: Option<&Value>,
    ) -> Result<Option<Value>, String> {
        match self {
            Self::Catalog(catalog) => catalog
                .immediate(|| {
                    let presets = catalog.presets()?;
                    if expected.is_some() && presets.get(name).is_none() {
                        return Err(grainy_catalog::Error::Invalid(tr("교체할 프리셋이 삭제되었습니다.")));
                    }
                    if let Some(previous) = presets.get(name).filter(|v| Some(*v) != expected) {
                        return Ok(Some(previous.clone()));
                    }
                    catalog.save_preset(name, settings)?;
                    Ok(None)
                })
                .map_err(text),
            Self::Memory(list) => {
                if expected.is_some() && !list.iter().any(|(n, _)| n == name) {
                    return Err(tr("교체할 프리셋이 삭제되었습니다."));
                }
                if let Some((_, previous)) = list.iter().find(|(n, v)| n == name && Some(v) != expected) {
                    return Ok(Some(previous.clone()));
                }
                self.save(name, settings)?;
                Ok(None)
            }
        }
    }

    /// Port of `Catalog.delete_preset`.
    pub fn delete(&mut self, name: &str) -> Result<(), String> {
        match self {
            Self::Catalog(catalog) => catalog.delete_preset(name).map_err(text),
            Self::Memory(list) => {
                list.retain(|(n, _)| n != name);
                Ok(())
            }
        }
    }
}

fn memory_put(list: &mut Vec<(String, Value)>, name: &str, value: Value) {
    list.retain(|(n, _)| n != name);
    list.push((name.to_owned(), value));
    list.sort_by(|a, b| a.0.cmp(&b.0));
}

/// `adobe_preset.translate(record)` (base `None`, RAW) as `{'settings': ..., 'mapped': [...]}`; refused without a
/// mapped value, as `Catalog.save_adobe_preset` does.
fn translated(record: &Value) -> Result<Value, String> {
    let record = record.as_object().ok_or("the Adobe preset source is not a record")?;
    let converted = grainy_adobe::preset::translate(record, None, true).map_err(|e| e.message)?;
    if converted.mapped.is_empty() {
        return Err("변환 가능한 프리셋 보정이 없습니다.".to_owned());
    }
    // Stored in the defaults' key order, as the oracle's `normalized` leaves them.
    let ordered = grainy_catalog::settings(&Value::Object(converted.settings.0)).map_err(text)?;
    Ok(json!({"settings": ordered.0, "mapped": converted.mapped}))
}

// ---- applying -----------------------------------------------------------------------------------------------------

/// What `apply_preset` needs from outside the settings: `adobe_preset.resolve`, `optics.retarget` (without a lens
/// database a lens profile is kept only when the target photo's lens is the profile's) and
/// `dcp.camera_matches`.
struct Fit {
    error: std::cell::RefCell<Option<String>>,
}

impl Fitting for Fit {
    fn resolve(&self, preset: &Value, settings: &Value, path: &str) -> Result<Value, String> {
        let (Some(preset), Some(base)) = (preset.as_object(), settings.as_object()) else {
            return Err("TypeError".into());
        };
        grainy_adobe::preset::resolve(preset, base, path).map(|s| Value::Object(s.0)).map_err(|e| {
            *self.error.borrow_mut() = Some(e.message.clone());
            e.kind.python_name().to_owned()
        })
    }

    fn lens(&self, settings: &Value, info: &Value) -> Result<Value, LensMismatch> {
        let Some(data) = settings.get("lensfun").filter(|v| truthy(v)) else { return Ok(settings.clone()) };
        let name = info.get("lens").and_then(Value::as_str).unwrap_or("");
        let maker = data.get("maker").and_then(Value::as_str).unwrap_or("");
        let own = data.get("name").and_then(Value::as_str).unwrap_or("");
        if !name.is_empty() && grainy_lens::model_key(name, maker) != grainy_lens::model_key(own, maker) {
            *self.error.borrow_mut() = Some(tr("대상 렌즈가 달라 프로파일을 적용하지 않았습니다. "));
            return Err(LensMismatch);
        }
        Ok(settings.clone())
    }

    fn camera_matches(&self, profile: &Value, info: &Value) -> bool {
        grainy_raw::dcp::compiled(profile).map(|p| grainy_raw::dcp::camera_matches(&p, info)).unwrap_or(false)
    }
}

/// Port of `apply_preset`'s computation: the settings a preset gives for the photo `path` (with the stored
/// `info`): `adobe_preset.resolve`, the lens and RAW retargets, and the photo's own crop, rotation, straighten
/// and flip kept. `grainy_service::edits::preset_settings` does the steps.
pub fn applied(preset: &Value, settings: &Settings, path: &Path, info: &Value) -> Result<Settings, String> {
    let fit = Fit { error: Default::default() };
    let record = json!({"path": path.to_string_lossy(), "info": info});
    match preset_settings(preset, &Value::Object(settings.0.clone()), &record, &fit) {
        Ok(Value::Object(map)) => Ok(Settings(map)),
        Ok(_) => Err("the preset gave no settings".to_owned()),
        Err(error) => Err(fit.error.take().unwrap_or_else(|| error.to_string())),
    }
}

/// The stored `info` of a photo (`catalog.photo(id)['info']`); a photo without a catalogue entry gets its file
/// format, which is what the RAW retarget reads.
pub fn photo_info(folder: Option<&Path>, id: u64, path: &Path) -> Value {
    if let Some(folder) = folder {
        if let Ok(catalog) = Catalog::new(folder) {
            if let Ok(Some(row)) = catalog.photo(id as i64) {
                return row["info"].clone();
            }
        }
    }
    let format = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    json!({ "format": format })
}

/// Applies `preset` to the open photo of `doc` as `apply_preset` does after resolving: one undo step labelled
/// with the oracle's default label.
pub fn apply_to(doc: &mut dyn Document, preset: &Value, info: &Value) -> Result<(), String> {
    let Some(photo) = doc.current() else { return Ok(()) };
    let path = photo.path.clone();
    let edit = doc.edit_mut();
    edit.commit("보정 변경");
    let value = applied(preset, edit.settings(), &path, info)?;
    edit.replace(value, "보정 변경");
    Ok(())
}

// ---- importing and exporting ---------------------------------------------------------------------------------------

/// An Adobe preset waiting for the review box: its name in the library, the translated preset and the texts of
/// the box.
#[derive(Clone, Debug)]
pub struct Review {
    pub name: String,
    pub preset: Map<String, Value>,
    /// `preset[KEY]['preview']`.
    pub preview: String,
    /// `preset[KEY]['report']`.
    pub report: String,
}

/// What importing a file did.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// A Grainy preset was added under this name.
    Saved(String),
    /// An Adobe preset to review before it is added.
    Review(Review),
    /// A native import collided with a saved preset. Wait for the explicit replacement.
    Replace { name: String, settings: Settings, previous: Value },
}

/// The test develop of `import_preset`: `develop(np.full((32, 32, 3), .2), normalized(preset))`.
pub fn test_develop(settings: &Settings) -> Result<(), String> {
    let image = ndarray::Array3::<f32>::from_elem((32, 32, 3), 0.2);
    grainy_engine::develop(&image, &settings.0, &grainy_engine::Options::default()).map(|_| ()).map_err(text)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Port of `import_preset` after the file dialog: reads `path` and adds a Grainy preset (`.json`, or a Grainy
/// `.xmp` sidecar), or returns the Adobe preset (`.xmp`, `.lrtemplate`) for the review box.
pub fn import_file(store: &mut Store, path: &Path) -> Result<Outcome, String> {
    let suffix = path.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default();
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut name = stem.clone();
    // `data.get('settings') or data.get('edits')`
    let mut found: Option<Value> = None;
    if suffix == ".xmp" {
        let sidecar = grainy_library::xmp::read_sidecar(path).map_err(text)?;
        found = sidecar.settings.map(|s| Value::Object(s.0));
    } else if suffix != ".lrtemplate" {
        use std::io::Read;
        const MAX_PRESET_BYTES: usize = 16 * 1024 * 1024;
        let file = std::fs::File::open(path).map_err(text)?;
        let mut bytes = Vec::new();
        file.take(MAX_PRESET_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(text)?;
        if bytes.len() > MAX_PRESET_BYTES {
            return Err("프리셋 파일이 지원 크기(16MB)를 넘었습니다.".into());
        }
        let data: Value = serde_json::from_slice(&bytes).map_err(text)?;
        let Value::Object(data) = data else {
            return Err(format!("'{}' object has no attribute 'get'", type_name(&data)));
        };
        if let Some(Value::String(given)) = data.get("name") {
            name = given.clone();
        }
        found = match data.get("settings") {
            Some(v) if truthy(v) => Some(v.clone()),
            _ => data.get("edits").cloned(),
        };
    }
    let settings = match found {
        Some(Value::Object(map)) => Some(map),
        _ => None,
    };
    if settings.is_none() && (suffix == ".xmp" || suffix == ".lrtemplate") {
        let preset = grainy_adobe::preset::read(path).map_err(|e| e.message)?;
        let existing: HashSet<String> = store.list()?.into_iter().map(|(n, _)| n).collect();
        let mut name = stem.clone();
        let mut number = 2;
        while existing.contains(&name) {
            name = format!("{stem} ({number})");
            number += 1;
        }
        let record = preset.get(KEY).and_then(Value::as_object).ok_or("the Adobe preset has no source record")?;
        let field = |k: &str| record.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let review = Review { name, preview: field("preview"), report: field("report"), preset };
        return Ok(Outcome::Review(review));
    }
    let Some(settings) = settings else {
        return Err("Luma 보정값이 들어 있는 프리셋이 아닙니다. Adobe 현상값은 직접 호환되지 않습니다.".to_owned());
    };
    // Exercise the processing pipeline before accepting a foreign preset.
    let settings = normalized(&settings);
    test_develop(&settings)?;
    if let Some(previous) = store.save_checked(&name, &settings, None)? {
        return Ok(Outcome::Replace { name, settings, previous });
    }
    Ok(Outcome::Saved(name))
}

/// The tail of `import_preset` for an Adobe preset after 프리셋 추가: the test develop, then the catalogue.
pub fn add_reviewed(store: &mut Store, review: &Review) -> Result<(), String> {
    test_develop(&normalized(&review.preset))?;
    store.save_adobe(&review.name, &review.preset)
}

/// Port of `export_preset`'s file: `{'name': stem, 'settings': settings}`, indented by two spaces.
pub fn export_text(path: &Path, settings: &Settings) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    serde_json::to_string_pretty(&json!({"name": stem, "settings": settings.0})).unwrap_or_default()
}

// ---- the window's side -------------------------------------------------------------------------------------------

/// What the preset tree and its boxes keep between frames.
#[derive(Default)]
pub struct PresetState {
    hover: Option<(String, PhotoVersion)>,
    hover_settings: Option<Settings>,
    hover_revision: u64,
    applied: Option<AppliedPreset>,
    /// The user presets of the open library (or the session's, in memory).
    pub user: Vec<(String, Value)>,
    /// The library folder `user` was read for (`Some(None)`: no catalogue).
    pub loaded_for: Option<Option<PathBuf>>,
    /// The tree folders that are open (`opened` in `refresh_presets`), by key.
    pub open: HashSet<String>,
    /// The clicked row's key.
    pub selected: Option<String>,
}

type PhotoVersion = (u64, u64, u64);

fn version(cx: &AppContext) -> PhotoVersion {
    (cx.document_generation, cx.doc.current_id(), cx.doc.edit().version())
}

struct AppliedPreset {
    version: PhotoVersion,
    base: Settings,
    target: Settings,
    amount: f64,
    native_items: Option<[bool; 2]>,
    peers: HashMap<u64, SyncedPhoto>,
}

struct SyncedPhoto {
    base: Settings,
    last: Settings,
}

/// Preset amount is relative to the settings immediately before application.
/// Interpolate edit controls, keeping identifiers, masks and geometry intact.
pub fn at_amount(base: &Settings, target: &Settings, percent: f64) -> Settings {
    let t = percent.clamp(0.0, 200.0) / 100.0;
    if t == 0.0 {
        return base.clone();
    }
    if t == 1.0 {
        return target.clone();
    }
    fn interpolate(from: &Value, to: &Value, t: f64) -> Value {
        match (from, to) {
            (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
                Value::Array(a.iter().zip(b).map(|(a, b)| interpolate(a, b, t)).collect())
            }
            _ => match (from.as_f64(), to.as_f64()) {
                (Some(a), Some(b)) => Value::from(a + (b - a) * t),
                _ => to.clone(),
            },
        }
    }
    // Keep the target control points' x positions and scale their vertical displacement.
    // The renderer still evaluates the resulting point list with its original curve routine.
    fn curve_at_amount(from: &Value, to: &Value, t: f64) -> Value {
        let (Some(base), Some(points)) = (from.as_array(), to.as_array()) else { return to.clone() };
        let mut out = points.clone();
        for point in &mut out {
            let (Some(x), Some(y)) = (point[0].as_f64(), point[1].as_f64()) else { return to.clone() };
            let mut reference = x;
            for pair in base.windows(2) {
                if let (Some(x0), Some(y0), Some(x1), Some(y1)) =
                    (pair[0][0].as_f64(), pair[0][1].as_f64(), pair[1][0].as_f64(), pair[1][1].as_f64())
                {
                    if x >= x0 && x <= x1 && x1 > x0 {
                        reference = y0 + (y1 - y0) * (x - x0) / (x1 - x0);
                        break;
                    }
                }
            }
            point[1] = Value::from((reference + (y - reference) * t).clamp(0., 1.));
        }
        Value::Array(out)
    }
    let mut result = target.clone();
    for (key, value) in &mut result.0 {
        if base.value(key) == value {
            continue;
        }
        if key == "curve" {
            *value = curve_at_amount(base.value(key), value, t);
            continue;
        }
        if key == "rgb_curves" {
            if let Some(curves) = value.as_array_mut() {
                for (i, curve) in curves.iter_mut().enumerate() {
                    *curve = curve_at_amount(&base.value(key)[i], curve, t);
                }
            }
            continue;
        }
        if matches!(
            key.as_str(),
            "tone_version"
                | "detail_version"
                | "rotation"
                | "video_time"
                | "crop"
                | "raw_neutral"
                | "lensfun"
                | "dcp_profile"
                | "masks"
                | "retouch"
                | "panels_off"
                | "guides"
        ) {
            continue;
        }
        if value.is_number() || matches!(key.as_str(), "hsl" | "grading" | "calibration" | "parametric" | "bw_mix") {
            *value = interpolate(base.value(key), value, t);
        }
    }
    for (asset, amount) in
        [("film_look", "film_preset_amount"), ("creative_profile", "profile_amount"), ("dcp_profile", "dcp_amount")]
    {
        if target.bool(asset) && base.value(asset) != target.value(asset) {
            result.set(amount, (target.f64(amount) * t).clamp(0., 200.));
        }
    }
    result
}

fn preset<'a>(user: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    user.iter().chain(built_in()).find(|(n, _)| n == name).map(|(_, p)| p)
}

/// Only resolve a row on entering it. Preview submission uses the main renderer's fit cache.
pub fn hover(cx: &mut AppContext, key: Option<&str>) {
    let owner = version(cx);
    let state = cx.state::<PresetState>();
    if state.hover.as_ref().map(|(k, v)| (k.as_str(), *v)) == key.map(|k| (k, owner)) {
        return;
    }
    state.hover = key.map(|k| (k.to_owned(), owner));
    state.hover_settings = None;
    state.hover_revision += 1;
    let candidate = key.and_then(|k| k.strip_prefix("preset:")).and_then(|n| preset(&state.user, n)).cloned();
    if let Some(photo) = cx.doc.current() {
        let settings = if let Some(p) = candidate {
            applied(&p, cx.settings(), &photo.path, &cx.doc.photo_info(photo.id)).ok()
        } else {
            key.and_then(|k| k.strip_prefix("film:")).map(|id| grainy_film::with_film(cx.settings(), id, &[]))
        };
        cx.state::<PresetState>().hover_settings = settings;
    }
    cx.egui.request_repaint();
}

pub(crate) fn preview(cx: &AppContext) -> Option<(u64, &Settings)> {
    let state = cx.state_ref::<PresetState>()?;
    let (_, owner) = state.hover.as_ref()?;
    if *owner != version(cx) || cx.before || !cx.sides || !cx.foldouts.contains("presets") {
        return None;
    }
    Some((state.hover_revision, state.hover_settings.as_ref()?))
}

pub(crate) fn amount(cx: &AppContext) -> Option<f64> {
    let applied = cx.state_ref::<PresetState>()?.applied.as_ref()?;
    (applied.version == version(cx)).then_some(applied.amount)
}

pub(crate) fn change_amount(cx: &mut AppContext, amount: f64, finish: bool) {
    if self::amount(cx).is_none() {
        return;
    }
    let applied = cx.state::<PresetState>().applied.as_mut().unwrap();
    if applied.amount != amount {
        applied.amount = amount;
        let value = at_amount(&applied.base, &applied.target, amount);
        cx.doc.edit_mut().set_all(value);
        let owner = version(cx);
        cx.state::<PresetState>().applied.as_mut().unwrap().version = owner;
    }
    if finish {
        let changed = cx.doc.edit_mut().commit("프리셋");
        sync_native_amount(cx, changed);
    }
}

/// Auto Sync normally sends a delta from the open photo. For native presets, remember
/// each receiving photo's starting settings so changing the amount can reverse that delta.
fn sync_native_amount(cx: &mut AppContext, open_changed: bool) {
    if !cx.state::<super::sync::SyncState>().auto {
        return;
    }
    let Some(mut applied) = cx.state::<PresetState>().applied.take() else { return };
    if let Some(included) = applied.native_items {
        if let Err(message) = sync_native_targets(cx, &mut applied, included, open_changed) {
            preset_review::show_error(cx, &message);
        }
    }
    cx.state::<PresetState>().applied = Some(applied);
}

fn sync_native_targets(
    cx: &mut AppContext,
    applied: &mut AppliedPreset,
    included: [bool; 2],
    open_changed: bool,
) -> Result<(), String> {
    // Store the open edit once. The per-photo writes below handle its Auto Sync.
    cx.doc.flush()?;
    cx.state::<super::sync::SyncState>().syncing = true;
    super::sync::after_flush(cx);
    cx.state::<super::sync::SyncState>().syncing = false;

    let open = cx.doc.current_id();
    let keys = cx.state::<super::sync::SyncState>().copy_keys.clone();
    let original = crate::state::Commit {
        label: String::new(),
        whole_reset: false,
        slider_reset: None,
        sync_scope: crate::state::SyncScope::Live,
        previous: applied.base.clone(),
        settings: applied.target.clone(),
    };
    let (mut changes, mut panels) = super::sync::auto_changes(&original, &keys);
    // An included item owns its switch even if the source already had the same list.
    for ((key, panel), include) in PRESET_LOCALS.into_iter().zip(included) {
        if include && keys.contains(key) {
            changes.insert(key.into(), applied.target.value(key).clone());
            if !panels.contains(&panel) {
                panels.push(panel);
            }
        }
    }
    if changes.is_empty() && panels.is_empty() && applied.peers.is_empty() {
        return Ok(());
    }
    let mut targets = Vec::new();
    let mut values = Vec::new();
    for i in cx.doc.selected_indices() {
        let id = cx.doc.photos()[i].id;
        if id == open || (applied.amount == 0.0 && !applied.peers.contains_key(&id)) {
            continue;
        }
        let own = cx.doc.stored_settings_of(id)?;
        let peer = applied.peers.entry(id).or_insert_with(|| SyncedPhoto { base: own.clone(), last: own.clone() });
        // An independent edit on the receiving photo supersedes this amount control.
        if !crate::state::settings_eq(&own, &peer.last) {
            continue;
        }
        let value = if applied.amount == 0.0 {
            peer.base.clone()
        } else {
            let mut full = peer.base.clone();
            full.0.extend(changes.clone());
            let scaled = at_amount(&peer.base, &full, applied.amount);
            let patch = scaled
                .0
                .into_iter()
                .filter(|(key, value)| changes.contains_key(key) || peer.base.value(key) != value)
                .collect();
            super::sync::auto_target(cx, id, &patch, &panels, &applied.target, &own)?
        };
        targets.push(id);
        values.push(value);
    }
    let mut changed = cx.doc.edit_photos_batch_own(&targets, &values, "Auto Sync")?;
    // Remember what storage returns, so a value it adjusts never looks like an independent edit.
    for (id, value) in targets.into_iter().zip(values) {
        let last = cx.doc.stored_settings_of(id).unwrap_or_else(|_| normalized(&value.0));
        applied.peers.get_mut(&id).unwrap().last = last;
    }
    if !changed.is_empty() {
        if open_changed {
            changed.push(open);
        }
        super::edit::batch_status(cx, "Auto Sync", &changed);
    }
    Ok(())
}

/// Runs `work` on a second connection to the library's presets; `done` follows on the window's thread, after the
/// list was refreshed (`refresh_presets`). An error opens the error box.
fn store_job<T: Send + 'static>(
    cx: &mut AppContext,
    work: impl FnOnce(&mut Store) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(&mut AppContext, T) + 'static,
) {
    let folder = cx.doc.library_folder();
    let memory = cx.state::<PresetState>().user.clone();
    let owner = folder.clone();
    let generation = cx.document_generation;
    cx.state::<PresetState>().loaded_for = Some(folder.clone());
    cx.jobs.spawn(
        "preset",
        tr("프리셋"),
        move |_| {
            let mut store = Store::open(folder.as_deref(), &memory)?;
            let result = work(&mut store)?;
            Ok((result, store.list()?))
        },
        move |cx: &mut AppContext, result| match result {
            Ok((value, list)) => {
                if cx.document_generation == generation && cx.doc.library_folder() == owner {
                    let state = cx.state::<PresetState>();
                    if state.user != list {
                        state.hover = None;
                        state.hover_settings = None;
                        state.hover_revision += 1;
                    }
                    state.user = list;
                    done(cx, value);
                }
            }
            Err(message) => {
                preset_review::show_error(cx, &message);
            }
        },
    );
}

/// Reads the presets of the open library when the tree needs them (the library changed or was not read yet).
pub fn ensure_loaded(cx: &mut AppContext) {
    let folder = cx.doc.library_folder();
    let state = cx.state::<PresetState>();
    if state.loaded_for.as_ref() == Some(&folder) {
        return;
    }
    if folder.is_none() || state.loaded_for.as_ref().is_some_and(|f| f.is_some()) {
        state.user.clear();
    }
    state.loaded_for = Some(folder.clone());
    if folder.is_some() {
        store_job(cx, |_| Ok(()), |_, ()| {});
    }
}

/// Port of `apply_preset`: the preset `name` of the tree on the open photo (a background job fits it to the
/// photo; the result is applied if the same photo is still open and unchanged).
pub fn apply(cx: &mut AppContext, name: &str) {
    let Some(photo) = cx.doc.current() else { return };
    let (id, path) = (photo.id, photo.path.clone());
    let Some(preset) = preset(&cx.state::<PresetState>().user, name).cloned() else { return };
    cx.doc.edit_mut().commit("보정 변경");
    cx.flush();
    let edit = cx.doc.edit();
    let (settings, version) = (edit.settings().clone(), edit.version());
    let generation = cx.document_generation;
    let info = cx.doc.photo_info(id);
    cx.jobs.spawn(
        "preset",
        tr("프리셋"),
        move |_| {
            applied(&preset, &settings, &path, &info).map(|target| {
                let native_items =
                    preset.get(KEY).is_none().then(|| PRESET_LOCALS.map(|(key, _)| preset_includes(&preset, key)));
                (settings, target, native_items)
            })
        },
        move |cx: &mut AppContext, result| {
            if cx.document_generation != generation || cx.doc.current_id() != id || cx.doc.edit().version() != version {
                return;
            }
            match result {
                Ok((base, target, native_items)) => {
                    let changed = !crate::state::settings_eq(&base, &target);
                    cx.doc.edit_mut().replace(target.clone(), "보정 변경");
                    let owner = self::version(cx);
                    cx.state::<PresetState>().applied = Some(AppliedPreset {
                        version: owner,
                        base,
                        target,
                        amount: 100.0,
                        native_items,
                        peers: HashMap::new(),
                    });
                    sync_native_amount(cx, changed);
                    cx.before = false;
                }
                Err(message) => preset_review::show_error(cx, &message),
            }
        },
    );
}

/// The click on a film of the tree: `StudioTools.change_film`.
pub fn film(cx: &mut AppContext, id: &str) {
    if cx.doc.current().is_some() {
        let base = cx.settings().clone();
        cx.change_film(id);
        let target = cx.settings().clone();
        let owner = version(cx);
        cx.state::<PresetState>().applied = Some(AppliedPreset {
            version: owner,
            base,
            target,
            amount: 100.,
            native_items: None,
            peers: HashMap::new(),
        });
    }
}

/// 현재 보정을 프리셋으로 저장: asks for a name.
fn save(cx: &mut AppContext, _: &Invocation) {
    if cx.doc.current().is_none() {
        return;
    }
    cx.open_dialog(Box::new(NamePrompt::new()));
}

/// Save the current edit using the default local-item choices.
pub fn save_named(cx: &mut AppContext, name: &str) {
    if cx.doc.current().is_some() {
        save_choice(cx, name, cx.settings().clone(), [false; 2], None);
    }
}

pub(crate) fn with_items(mut settings: Settings, include: [bool; 2]) -> Settings {
    for ((key, panel), keep) in PRESET_LOCALS.into_iter().zip(include) {
        if !keep {
            settings.set(key, json!([]));
            if let Some(off) = settings.0.get_mut("panels_off").and_then(Value::as_array_mut) {
                off.retain(|name| name != panel);
            }
        }
    }
    settings
}

pub(crate) fn save_choice(
    cx: &mut AppContext,
    name: &str,
    source: Settings,
    include: [bool; 2],
    previous: Option<Value>,
) {
    let name = if previous.is_some() { name } else { name.trim() }.to_owned();
    if name.is_empty() {
        return;
    }
    let settings = with_items(source.clone(), include);
    store_job(
        cx,
        move |store| {
            let collision = store.save_checked(&name, &settings, previous.as_ref())?;
            Ok((name, collision))
        },
        move |cx, (name, collision)| {
            if let Some(existing) = collision {
                cx.open_dialog(Box::new(NamePrompt::replace(name, source, include, existing)));
            } else {
                cx.state::<PresetState>().open.insert("others".to_owned());
            }
        },
    );
}

/// 프리셋 파일 가져오기: a file dialog, then [`import_path`].
fn import(cx: &mut AppContext, _: &Invocation) {
    let filter = ("사진 프리셋 (*.json *.xmp *.lrtemplate)".to_owned(), vec!["json", "xmp", "lrtemplate"]);
    let start = cx.doc.current().and_then(|p| p.path.parent().map(PathBuf::from));
    cx.open_dialog(Box::new(FileWait::open(tr("프리셋 가져오기"), filter, start, import_path)));
}

/// `import_preset` for the chosen `path`.
pub fn import_path(cx: &mut AppContext, path: PathBuf) {
    store_job(
        cx,
        move |store| import_file(store, &path),
        |cx, outcome| match outcome {
            Outcome::Review(review) => cx.open_dialog(Box::new(PresetReview::new(review))),
            Outcome::Replace { name, settings, previous } => {
                let include = ["masks", "retouch"].map(|k| settings.value(k).as_array().is_some_and(|v| !v.is_empty()));
                cx.open_dialog(Box::new(NamePrompt::replace(name, settings, include, previous)));
            }
            Outcome::Saved(_) => {}
        },
    );
}

/// 프리셋 추가 of the review box: the test develop and the catalogue.
pub fn add_review(cx: &mut AppContext, review: Review) {
    store_job(cx, move |store| add_reviewed(store, &review), |_, ()| {});
}

/// 프리셋 파일 내보내기: a save dialog, then the file with the current settings.
fn export(cx: &mut AppContext, _: &Invocation) {
    let filter = ("Grainy preset (*.json)".to_owned(), vec!["json"]);
    let start = cx.doc.current().and_then(|p| p.path.parent().map(PathBuf::from));
    cx.open_dialog(Box::new(FileWait::save(
        tr("현재 보정 프리셋 내보내기"),
        "preset.luma.json",
        filter,
        start,
        export_to,
    )));
}

/// Confirm the included items after choosing the export path.
pub fn export_to(cx: &mut AppContext, path: PathBuf) {
    cx.open_dialog(Box::new(NamePrompt::export(path, cx.settings().clone())));
}

pub(crate) fn write_export(cx: &mut AppContext, path: PathBuf, settings: Settings) {
    cx.jobs.spawn(
        "preset",
        tr("프리셋"),
        move |_| crate::paths::write_json(&path, &export_text(&path, &settings)).map_err(text),
        |cx: &mut AppContext, result| {
            if let Err(message) = result {
                preset_review::show_error(cx, &message);
            }
        },
    );
}

/// 사용자 프리셋 삭제: the names are read, then the choice box opens.
fn delete(cx: &mut AppContext, _: &Invocation) {
    store_job(
        cx,
        |_| Ok(()),
        |cx, ()| {
            let names: Vec<String> = cx.state::<PresetState>().user.iter().map(|(n, _)| n.clone()).collect();
            if names.is_empty() {
                preset_review::show_error(cx, &tr("삭제할 사용자 프리셋이 없습니다."));
            } else {
                cx.open_dialog(Box::new(PresetDelete::new(names)));
            }
        },
    );
}

/// `delete_preset` after the choice box.
pub fn delete_named(cx: &mut AppContext, name: String) {
    store_job(cx, move |store| store.delete(&name), |_, ()| {});
}

/// The tooltip of a film row (`refresh_presets`): name, kind and ISO.
pub fn film_tooltip(entry: &grainy_film::Entry) -> String {
    let mut parts = vec![entry.name.clone(), tr(entry.raw["kind_title"].as_str().unwrap_or(""))];
    if let Some(iso) = entry.raw.get("iso").filter(|v| truthy(v)) {
        parts.push(format!("ISO {}", iso_text(iso)));
    }
    parts.join(" · ")
}

fn iso_text(iso: &Value) -> String {
    iso.as_str().map(str::to_owned).unwrap_or_else(|| iso.to_string())
}

#[test]
fn preset_amount_uses_the_original_edit_for_each_adjustment() {
    let mut base = defaults();
    base.set("contrast", -10);
    let mut target = base.clone();
    target.set("contrast", 20);
    assert_eq!(at_amount(&base, &target, 0.0), base);
    assert_eq!(at_amount(&base, &target, 100.0), target);
    assert_eq!(at_amount(&base, &target, 50.0).f64("contrast"), 5.0);
    assert_eq!(at_amount(&base, &target, 200.0).f64("contrast"), 50.0);
}

#[cfg(test)]
mod local_tests;
