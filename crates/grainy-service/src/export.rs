//! Export naming and planning (`photo_service` "export"): naming templates, safe file names, folders the AI
//! program names, plans with collision numbers, planned sizes and the export loop. Rendering and writing a file
//! are injected ([`Exporter`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use grainy_catalog::folders::Platform;
use grainy_core::export::{CollisionPolicy, ExportSpec, OutputSharpen, TiffCompression, Watermark, WatermarkKind};
use grainy_platform::export_safety::{
    insert_protected_path, platform_path_key, preflight_file, preflight_original_pair, resolved_path,
    sidecar_path_key as safe_sidecar_path_key, strip_verbatim_prefix, with_xmp_extension, OverwriteGuard,
    OverwriteRefusal, ReceiptStore, TargetDisposition,
};
use serde_json::{json, Map, Value};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

use crate::pyutil::{get, int_or_zero, path_str, path_text, repr, resolved, round_int, strip, text, truthy};
use crate::{service, Error, Failure, Result, IMAGE_EXTENSIONS, PRESET_KEY};

/// Port of `photo_service.TOKENS`: naming tokens that can be empty for a photo.
pub const TOKENS: [&str; 4] = ["film", "preset", "camera", "date"];
/// All optional naming tokens (legacy + Lightroom-parity date/custom/preset tokens).
pub const ALL_TOKENS: [&str; 10] =
    ["film", "preset", "camera", "date", "custom", "yyyymmdd", "year", "month", "day", "export_preset"];
/// Port of `photo_service.OWN_TEXT`.
pub const OWN_TEXT: &str = "a folder Grainy manages itself (its library, settings or program); choose another folder";
const EMPTY: char = '\0';
const NAMING_MESSAGE: &str =
    "naming may contain only {stem}, {n} or {n:02d}..{n:06d}, {film}, {preset}, {camera}, {date} and no path characters";
/// Port of `quick_export.SUFFIXES`.
pub const SUFFIXES: [(&str, &str); 9] = [
    ("JPEG", ".jpg"),
    ("AVIF", ".avif"),
    ("AVIF HDR 10-bit", ".avif"),
    ("JPEG XL", ".jxl"),
    ("PNG", ".png"),
    ("PNG 16-bit", ".png"),
    ("TIFF 16-bit", ".tif"),
    ("TIFF 8-bit", ".tif"),
    ("TIFF HDR 32-bit", ".tif"),
];

/// Port of `photo_service.DEVICES`: Windows device names.
fn is_device(name: &str) -> bool {
    matches!(name, "CON" | "PRN" | "AUX" | "NUL")
        || (name.len() == 4
            && (name.starts_with("COM") || name.starts_with("LPT"))
            && name.as_bytes()[3].is_ascii_digit()
            && name.as_bytes()[3] != b'0')
}

/// `name.split('.')[0].strip().upper()`, normalizing superscript digits (`COM¹`, `LPT²`).
fn device_part(name: &str) -> String {
    strip(name.split('.').next().unwrap_or(""))
        .to_uppercase()
        .chars()
        .map(|c| match c {
            '¹' => '1',
            '²' => '2',
            '³' => '3',
            other => other,
        })
        .collect()
}

fn unsafe_char(c: char) -> bool {
    "<>:\"/\\|?*".contains(c) || c.is_control()
}

/// `str.translate(UNSAFE)`: path and control characters become '_'.
fn translate(s: &str) -> String {
    s.chars().map(|c| if unsafe_char(c) { '_' } else { c }).collect()
}

fn rstrip_dot_space(s: &str) -> &str {
    s.trim_end_matches(['.', ' '])
}

/// The naming grammar `photo_service.NAMING` matches in full.
fn naming_matches(naming: &str) -> bool {
    let mut rest = naming;
    if rest.is_empty() {
        return false;
    }
    while let Some(c) = rest.chars().next() {
        if c == '{' {
            let Some(end) = rest.find('}') else { return false };
            let field = &rest[1..end];
            let ok = matches!(field, "stem" | "n" | "film" | "preset" | "camera" | "date")
                || (field.len() == 5
                    && field.starts_with("n:0")
                    && field.ends_with('d')
                    && (b'2'..=b'6').contains(&field.as_bytes()[3]));
            if !ok {
                return false;
            }
            rest = &rest[end + 1..];
        } else if c == '}' || unsafe_char(c) {
            return false;
        } else {
            rest = &rest[c.len_utf8()..];
        }
    }
    true
}

/// `naming.format(stem=..., n=..., film=..., preset=..., camera=..., date=...)` for the naming grammar.
fn format_naming(naming: &str, stem: &str, n: i64, values: &[(&str, String)]) -> Result<String> {
    let mut out = String::new();
    let mut rest = naming;
    while let Some(start) = rest.find(['{', '}']) {
        out.push_str(&rest[..start]);
        if rest[start..].starts_with('}') {
            return Err(Error::Value("Single '}' encountered in format string".into()));
        }
        let Some(end) = rest[start..].find('}').map(|e| e + start) else {
            return Err(Error::Value("Single '{' encountered in format string".into()));
        };
        let field = &rest[start + 1..end];
        let (name, spec) = field.split_once(':').unwrap_or((field, ""));
        let value = match name {
            "stem" => stem.to_owned(),
            "n" => n.to_string(),
            other => values
                .iter()
                .find(|(k, _)| *k == other)
                .map(|(_, v)| v.clone())
                .ok_or_else(|| Error::Key(repr(other)))?,
        };
        if spec.is_empty() {
            out.push_str(&value);
        } else if name == "n" {
            let width = spec.trim_start_matches('0').trim_end_matches('d').parse::<usize>().unwrap_or(0);
            if spec.starts_with('0') {
                out.push_str(&format!("{n:0width$}"));
            } else {
                out.push_str(&format!("{n:>width$}"));
            }
        } else {
            return Err(Error::Value(format!("Invalid format specifier '{spec}'")));
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Port of `photo_service.check_naming`: only the naming tokens, with file-name characters.
pub fn check_naming(naming: &Value) -> Result<()> {
    let Some(naming) = naming.as_str() else { return Err(service(NAMING_MESSAGE)) };
    let length = naming.chars().count();
    if !(1..=80).contains(&length) || naming.ends_with(['.', ' ']) || !naming_matches(naming) {
        return Err(service(NAMING_MESSAGE));
    }
    let values = [
        ("film", "Film".to_owned()),
        ("preset", "Preset".to_owned()),
        ("camera", "Camera".to_owned()),
        ("date", "2026-01-01".to_owned()),
    ];
    let name = format_naming(naming, "photo", 1, &values).map_err(|_| service(NAMING_MESSAGE))?;
    if strip(&name).is_empty() || crate::pyutil::name(&name) != name || is_device(&device_part(&name)) {
        return Err(service(NAMING_MESSAGE));
    }
    Ok(())
}

/// Validates an export filename template supporting both legacy tokens and Lightroom-parity tokens
/// (`{custom}`, `{yyyymmdd}`, `{year}`, `{month}`, `{day}`, `{export_preset}`).
pub fn check_export_naming(naming: &Value) -> Result<()> {
    let Some(naming) = naming.as_str() else {
        return Err(service(NAMING_MESSAGE));
    };
    if let Err(err) = grainy_core::export::validate_naming_template(naming) {
        if err.contains("invalid filename character") {
            return Err(service(NAMING_MESSAGE));
        }
        return Err(service(err));
    }
    let values = [
        ("film", "Film".to_owned()),
        ("preset", "Preset".to_owned()),
        ("camera", "Camera".to_owned()),
        ("date", "2026-01-01".to_owned()),
        ("custom", "Custom".to_owned()),
        ("yyyymmdd", "20260101".to_owned()),
        ("year", "2026".to_owned()),
        ("month", "01".to_owned()),
        ("day", "01".to_owned()),
        ("export_preset", "Web".to_owned()),
    ];
    let name = format_naming(naming, "photo", 1, &values).map_err(|_| service(NAMING_MESSAGE))?;
    if strip(&name).is_empty() || crate::pyutil::name(&name) != name || is_device(&device_part(&name)) {
        return Err(service(NAMING_MESSAGE));
    }
    Ok(())
}

/// `photo_service._safe`: a metadata value as part of a file name.
fn safe(value: &str, limit: usize) -> String {
    let translated = translate(value);
    let cut: String = strip(&translated).chars().take(limit).collect();
    rstrip_dot_space(&cut).to_owned()
}

/// Starting code points of the Unicode decimal-digit (Nd) runs of ten, for Python's `\d`.
const ND_ZEROS: [u32; 64] = [
    0x30, 0x660, 0x6F0, 0x7C0, 0x966, 0x9E6, 0xA66, 0xAE6, 0xB66, 0xBE6, 0xC66, 0xCE6, 0xD66, 0xDE6, 0xE50, 0xED0,
    0xF20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80, 0x1A90, 0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620,
    0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0, 0xFF10, 0x104A0, 0x10D30, 0x11066, 0x110F0, 0x11136, 0x111D0,
    0x112F0, 0x11450, 0x114D0, 0x11650, 0x116C0, 0x11730, 0x118E0, 0x11950, 0x11C50, 0x11D50, 0x11DA0, 0x11F50,
    0x16A60, 0x16AC0, 0x16B50, 0x1E140, 0x1E2F0, 0x1E4F0, 0x1E950, 0x1FBF0, 0x1D7CE,
];

fn decimal(c: char) -> bool {
    let c = c as u32;
    if (0x1D7CE..=0x1D7FF).contains(&c) {
        return true;
    }
    ND_ZEROS.iter().any(|z| (*z..z + 10).contains(&c))
}

/// `re.match(r'(\d{4})[:\-](\d{2})[:\-](\d{2})', stamp)` as `YYYY-MM-DD`.
fn date_of(stamp: &str) -> String {
    let chars: Vec<char> = stamp.chars().collect();
    let digits =
        |range: std::ops::Range<usize>| chars.get(range.clone()).is_some_and(|c| c.iter().all(|c| decimal(*c)));
    let sep = |i: usize| chars.get(i).is_some_and(|c| *c == ':' || *c == '-');
    if digits(0..4) && sep(4) && digits(5..7) && sep(7) && digits(8..10) {
        let part = |r: std::ops::Range<usize>| chars[r].iter().collect::<String>();
        format!("{}-{}-{}", part(0..4), part(5..7), part(8..10))
    } else {
        String::new()
    }
}

fn or_empty(value: &Value) -> Value {
    if truthy(value) {
        value.clone()
    } else {
        Value::Object(Map::new())
    }
}

/// Port of `photo_service.name_values`: `{film, preset, camera, date}` of a catalogue record; '' where none.
pub fn name_values(record: &Value) -> Map<String, Value> {
    let settings = or_empty(get(record, "settings"));
    let info = or_empty(get(record, "info"));
    let extras = or_empty(get(record, "user_metadata"));
    let film = get(&settings, "film_look").as_str().and_then(grainy_film::entry);
    let first = |values: [&Value; 2]| values.into_iter().find(|v| truthy(v)).map(text).unwrap_or_default();
    let stamp = first([get(&extras, "DateTimeOriginal"), get(&info, "date")]);
    let mut out = Map::new();
    out.insert("film".into(), film.map(|f| safe(&f.name, 60)).unwrap_or_default().into());
    out.insert("preset".into(), safe(&first([get(&extras, PRESET_KEY), &Value::Null]), 60).into());
    out.insert("camera".into(), safe(&first([get(&info, "camera"), &Value::Null]), 60).into());
    out.insert("date".into(), date_of(&stamp).into());
    out
}

/// Extended naming token values (`{film, preset, camera, date, yyyymmdd, year, month, day, custom, export_preset}`).
pub fn name_values_ext(record: &Value, custom_text: &str, export_preset: &str) -> Map<String, Value> {
    let mut out = name_values(record);
    let date = out.get("date").and_then(Value::as_str).unwrap_or("");
    let (year, month, day, yyyymmdd) = if date.len() == 10 && date.is_ascii() {
        let y = &date[0..4];
        let m = &date[5..7];
        let d = &date[8..10];
        (y.to_owned(), m.to_owned(), d.to_owned(), format!("{y}{m}{d}"))
    } else {
        (String::new(), String::new(), String::new(), String::new())
    };
    out.insert("year".into(), year.into());
    out.insert("month".into(), month.into());
    out.insert("day".into(), day.into());
    out.insert("yyyymmdd".into(), yyyymmdd.into());
    out.insert("custom".into(), safe(custom_text, 60).into());
    out.insert("export_preset".into(), safe(export_preset, 60).into());
    out
}

fn fill_stem(naming: &str, stem: &str, n: i64, values: &Map<String, Value>, tokens: &[&str]) -> Result<String> {
    let filled: Vec<(&str, String)> = tokens
        .iter()
        .map(|k| {
            let v = values.get(*k).filter(|v| truthy(v)).map(text).unwrap_or_else(|| EMPTY.to_string());
            (*k, v)
        })
        .collect();
    let mut name = format_naming(naming, stem, n, &filled)?;
    if !name.contains(EMPTY) {
        return Ok(name);
    }
    let separator = |c: char| matches!(c, ' ' | '_' | '.' | '-');
    while let Some(at) = name.find(EMPTY) {
        if at == 0 {
            let mut rest = &name[1..];
            if rest.starts_with(separator) {
                rest = &rest[1..];
            }
            name = rest.to_owned();
        } else {
            let before = name[..at].chars().last().filter(|c| separator(*c));
            let start = before.map_or(at, |c| at - c.len_utf8());
            name = format!("{}{}", &name[..start], &name[at + 1..]);
        }
    }
    let result = rstrip_dot_space(strip(&name)).to_owned();
    Ok(if result.is_empty() { stem.to_owned() } else { result })
}

/// Port of `photo_service.file_stem`: naming filled in; an empty token goes with one separator before it (after
/// it when it starts the name); an empty result is the source's stem.
pub fn file_stem(naming: &str, stem: &str, n: i64, values: &Map<String, Value>) -> Result<String> {
    fill_stem(naming, stem, n, values, &TOKENS)
}

/// Like [`file_stem`] but also resolves `{custom}`, `{yyyymmdd}`, `{year}`, `{month}`, `{day}` and `{export_preset}`.
pub fn file_stem_ext(naming: &str, stem: &str, n: i64, values: &Map<String, Value>) -> Result<String> {
    fill_stem(naming, stem, n, values, &ALL_TOKENS)
}

/// Live example filename for a single sample photo and export settings (used by the export dialog).
pub fn preview_filename(
    naming: &str,
    stem: &str,
    sequence_start: u32,
    values: &Map<String, Value>,
    format: &str,
    source_path: &str,
) -> Result<String> {
    check_export_naming(&Value::String(naming.to_owned()))?;
    let suffix = format_suffix(format, source_path)?;
    let expanded = file_stem_ext(naming, stem, i64::from(sequence_start.max(1)), values)?;
    Ok(safe_filename(&expanded, &suffix, 1))
}

fn platform() -> Platform {
    Platform::native()
}

fn owned_as_written(own: &[PathBuf], target: &Path) -> bool {
    own.iter().any(|root| platform().contains_folder(&path_text(root), &path_text(target)))
}

fn own_contains(own: &[PathBuf], target: &Path) -> Result<bool> {
    if owned_as_written(own, target) {
        return Ok(true);
    }
    let env = grainy_platform::Environment::current();
    let protected = ["Grainy", "Luma"].map(|name| grainy_platform::local_data(&env, name, None));
    for folder in own {
        let is_protected =
            protected.iter().any(|p| platform().path_key(&path_text(p)) == platform().path_key(&path_text(folder)));
        let folder = if is_protected {
            match (folder.parent(), folder.file_name()) {
                (Some(parent), Some(name)) => resolved(parent).map(|p| p.join(name)),
                _ => Ok(folder.clone()),
            }
        } else {
            resolved(folder)
        }
        .map_err(|e| Error::Failed(Failure::io(&e)))?;
        if platform().contains_folder(&path_text(&folder), &path_text(target)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Port of `photo_service.export_folder`: `root`, or one folder level below it, created when missing; never
/// inside one of Grainy's own folders.
pub fn export_folder(root: &Path, subfolder: Option<&Value>, own: &[PathBuf], create: bool) -> Result<PathBuf> {
    let io = |e: std::io::Error| Error::Failed(Failure::io(&e));
    if owned_as_written(own, root) {
        return Err(service(format!("the export folder is inside {OWN_TEXT}")));
    }
    let target = match subfolder {
        Some(sub) => {
            let message = "subfolder must be one folder name without path characters";
            let Some(s) = sub.as_str() else { return Err(service(message)) };
            let length = s.chars().count();
            let bad = !(1..=80).contains(&length)
                || s == "."
                || s == ".."
                || s.chars().any(unsafe_char)
                || s.ends_with(['.', ' '])
                || is_device(&device_part(s));
            if bad {
                return Err(service(message));
            }
            let child = root.join(s);
            if owned_as_written(own, &child) {
                return Err(service(format!("the export folder is inside {OWN_TEXT}")));
            }
            if std::fs::symlink_metadata(&child).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(service(message));
            }
            let target = resolved(&child).map_err(io)?;
            let base = resolved(root).map_err(io)?;
            let parent = target.parent().map(path_text).unwrap_or_default();
            let resolved_name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if platform().path_key(&parent) != platform().path_key(&path_text(&base))
                || platform().path_key(&resolved_name) != platform().path_key(s)
            {
                return Err(service(message));
            }
            target
        }
        None => resolved(root).map_err(io)?,
    };
    if own_contains(own, &target)? {
        return Err(service(format!("the export folder is inside {OWN_TEXT}")));
    }
    if create {
        if let Err(error) = std::fs::create_dir_all(&target) {
            return Err(service(format!(
                "the export folder cannot be created: {}",
                english_error(&Failure::io(&error))
            )));
        }
    }
    Ok(target)
}

/// Port of `photo_service.named_folder`: a folder the AI program named, absolute, resolved and outside Grainy's own
/// folders. It need not exist.
pub fn named_folder(value: &Value, own: &[PathBuf], what: &str) -> Result<PathBuf> {
    let text = value.as_str().filter(|t| !strip(t).is_empty() && !t.contains('\0'));
    let Some(text) = text else { return Err(service(format!("{what} must be a folder path"))) };
    let path = PathBuf::from(path_str(strip(text)));
    if !path.is_absolute() {
        return Err(service(format!("{what} must be an absolute folder path (with its drive or starting at /)")));
    }
    if owned_as_written(own, &path) {
        return Err(service(format!("{what} is inside {OWN_TEXT}")));
    }
    let path = resolved(&path).map_err(|_| service(format!("{what} cannot be used")))?;
    if own_contains(own, &path)? {
        return Err(service(format!("{what} is inside {OWN_TEXT}")));
    }
    Ok(path)
}

/// Result of [`image_files`].
#[derive(Clone, Debug, PartialEq)]
pub enum ImageFiles {
    /// Cancelled (`None`).
    Cancelled,
    /// More than the limit (`{'error': ...}`).
    TooMany(String),
    /// The files, sorted.
    Files(Vec<String>),
}

/// Port of `photo_service.image_files`: the image files Grainy imports in `folder` (and its subfolders).
pub fn image_files(
    folder: &Path,
    recursive: bool,
    cancel: &AtomicBool,
    limit: usize,
    own: &[PathBuf],
) -> Result<ImageFiles> {
    const MAX_DIR_DEPTH: usize = 64;
    const MAX_DIRS: usize = 10_000;
    let mut found = Vec::new();
    let mut pending = vec![(folder.to_path_buf(), 0usize)];
    let mut visited_dirs = 0usize;
    let io = |e: std::io::Error| Error::Failed(Failure::io(&e));
    while let Some((dir, depth)) = pending.pop() {
        visited_dirs += 1;
        if visited_dirs > MAX_DIRS {
            return Ok(ImageFiles::TooMany(format!(
                "more than {MAX_DIRS} subfolders; import fewer at a time (subfolders, or recursive false)"
            )));
        }
        let mut entries: Vec<_> = std::fs::read_dir(&dir).map_err(io)?.collect::<std::io::Result<_>>().map_err(io)?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if cancel.load(Ordering::SeqCst) {
                return Ok(ImageFiles::Cancelled);
            }
            let path = entry.path();
            let file_type = entry.file_type().map_err(io)?;
            if recursive && file_type.is_dir() && !file_type.is_symlink() && depth < MAX_DIR_DEPTH {
                pending.push((path.clone(), depth + 1));
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let suffix = crate::pyutil::suffix(&name).to_lowercase();
            if IMAGE_EXTENSIONS.contains(&suffix.as_str()) && path.is_file() {
                let resolved = named_folder(&Value::String(path_text(&path)), own, "import file")?;
                found.push(path_text(&resolved));
                if found.len() > limit {
                    return Ok(ImageFiles::TooMany(format!(
                        "more than {limit} image files; import fewer at a time (subfolders, or recursive false)"
                    )));
                }
            }
        }
    }
    found.sort();
    Ok(ImageFiles::Files(found))
}

/// Port of `photo_service.english_error`: stable English at the protocol boundary.
pub fn english_error(error: &Failure) -> String {
    match error.kind.as_str() {
        "PermissionError" => "permission denied".into(),
        "FileNotFoundError" => "file or folder not found".into(),
        "FileExistsError" => "output already exists; try again for a new name".into(),
        _ if error.is_os_error() => "file system operation failed".into(),
        "" => "operation failed (internal error)".into(),
        kind => format!("operation failed ({kind})"),
    }
}

/// Port of `photo_service.safe_filename`: a portable file name with room for its suffix and collision number.
pub fn safe_filename(stem: &str, suffix: &str, index: usize) -> String {
    let normal: String = stem.nfc().collect();
    let translated = translate(&normal);
    let mut stem = rstrip_dot_space(strip(&translated)).to_owned();
    if stem.is_empty() {
        stem = "photo".into();
    }
    let device: String = device_part(&stem)
        .chars()
        .map(|c| match c {
            '¹' => '1',
            '²' => '2',
            '³' => '3',
            c => c,
        })
        .collect();
    if is_device(&device) {
        stem = format!("_{stem}");
    }
    let mut tail = if index == 1 { suffix.to_owned() } else { format!("_{index}{suffix}") };
    while tail.len() > 250 || tail.encode_utf16().count() > 250 {
        tail.pop();
    }
    loop {
        let whole = format!("{stem}{tail}");
        if whole.len() <= 255 && whole.encode_utf16().count() <= 255 {
            break;
        }
        if stem.pop().is_none() {
            break;
        }
    }
    let stem = rstrip_dot_space(&stem);
    format!("{}{tail}", if stem.is_empty() { "photo" } else { stem })
}

fn key(name: &str) -> String {
    name.nfc().collect::<String>().case_fold().collect()
}

/// The suffix of an export format (`quick_export.SUFFIXES`), or the original's for `Original`.
fn format_suffix(format: &str, path: &str) -> Result<String> {
    if format == "Original" {
        return Ok(crate::pyutil::suffix(path));
    }
    SUFFIXES.iter().find(|(f, _)| *f == format).map(|(_, s)| (*s).to_owned()).ok_or_else(|| Error::Key(repr(format)))
}

/// `Path(name).with_suffix('.xmp').name`.
fn sidecar(name: &str) -> String {
    let suffix = crate::pyutil::suffix(name);
    format!("{}.xmp", &name[..name.len().saturating_sub(suffix.len())])
}

/// Structured reason why [`export_plans_with_options`] refused to plan an export item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanRefusal {
    /// Rejected by the shared overwrite safety gate.
    Overwrite(OverwriteRefusal),
    /// Two photos in the same export batch resolved to the same filename.
    BatchCollision,
    /// Two presets in a multi-preset export resolved to the same filename.
    MultiPresetCollision,
    /// Resolved output path would escape the chosen export folder.
    PathEscape,
}

impl PlanRefusal {
    /// Stable English message for MCP protocol, CLI and logs.
    pub fn english_message(&self) -> &'static str {
        match self {
            Self::Overwrite(r) => r.english_message(),
            Self::BatchCollision => {
                "two exported photos resolved to the same filename; include {stem} or {n} in the naming pattern"
            }
            Self::MultiPresetCollision => {
                "multiple presets resolved to the same filename; use distinct naming patterns or subfolders"
            }
            Self::PathEscape => "cannot export outside the chosen export folder",
        }
    }

    /// Korean source message matching `grainy-app/src/text.rs` translation keys.
    pub fn korean_message(&self) -> &'static str {
        match self {
            Self::Overwrite(r) => r.korean_message(),
            Self::BatchCollision => {
                "두 사진의 내보내기 파일 이름이 겹칩니다. 파일 이름 규칙에 {stem} 또는 {n}을 넣어 주세요."
            }
            Self::MultiPresetCollision => {
                "여러 프리셋의 내보내기 파일 이름이 겹칩니다. 프리셋마다 다른 파일 이름 규칙이나 하위 폴더를 지정해 주세요."
            }
            Self::PathEscape => "선택한 내보내기 폴더 바깥으로는 저장할 수 없습니다.",
        }
    }

    pub fn message(&self, english: bool) -> &'static str {
        if english {
            self.english_message()
        } else {
            self.korean_message()
        }
    }
}

impl std::fmt::Display for PlanRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.english_message())
    }
}

/// Action decided by [`export_plans_with_options`] for one export item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanAction {
    /// Write a new file (exclusive create).
    Write,
    /// Atomically replace an existing verified earlier Grainy export.
    Overwrite,
    /// Skip because a file already exists at this destination and collision policy is `Skip`.
    Skip,
    /// Refuse to export this item (e.g. unproven file, protected original, or collision in-batch).
    Refuse(PlanRefusal),
}

/// Planned destination and action for a single record.
#[derive(Clone, Debug)]
pub struct ExportPlan {
    pub record: Value,
    pub destination: String,
    pub action: PlanAction,
}

/// Canonical platform path key for collision and original-photo protection checks.
pub fn original_path_key(path: &Path) -> String {
    let real = resolved(path).unwrap_or_else(|_| path.to_path_buf());
    platform().path_key(&path_text(&real))
}

/// Port of `photo_service.export_plans`: `(record, destination)` with names reserved in memory only.
pub fn export_plans(records: &[Value], folder: &Path, format: &str, naming: &str) -> Result<Vec<(Value, String)>> {
    let mut reserved: HashSet<String> = HashSet::new();
    if folder.is_dir() {
        for entry in std::fs::read_dir(folder).map_err(|e| Error::Failed(Failure::io(&e)))? {
            let entry = entry.map_err(|e| Error::Failed(Failure::io(&e)))?;
            reserved.insert(key(&entry.file_name().to_string_lossy()));
        }
    }
    let folder_text = path_text(folder);
    let sep = if cfg!(windows) { "\\" } else { "/" };
    let mut plans = Vec::new();
    for (n, record) in records.iter().enumerate() {
        let path = crate::text_of(record, "path")?;
        let suffix = format_suffix(format, path)?;
        let stem = file_stem_ext(naming, &crate::pyutil::stem(path), n as i64 + 1, &name_values_ext(record, "", ""))?;
        let mut index = 1;
        let (name, side) = loop {
            let name = safe_filename(&stem, &suffix, index);
            let side = sidecar(&name);
            if !reserved.contains(&key(&name)) && (format != "Original" || !reserved.contains(&key(&side))) {
                break (name, side);
            }
            index += 1;
        };
        reserved.insert(key(&name));
        if format == "Original" {
            reserved.insert(key(&side));
        }
        plans.push((record.clone(), path_str(&format!("{folder_text}{sep}{name}"))));
    }
    Ok(plans)
}

/// Full collision-aware export planner honouring sequence start, extended tokens, collision policy
/// (`Rename` / `Skip` / `Overwrite`), verified overwrite receipts, and unconditional protection of original photos.
pub fn export_plans_with_options(records: &[Value], folder: &Path, options: &ExportOptions) -> Result<Vec<ExportPlan>> {
    export_plans_with_reserved(records, folder, options, &mut HashSet::new())
}

/// Like [`export_plans_with_options`], tracking claimed output paths across multiple batches in a
/// multi-preset export so two presets resolving to the same filename never overwrite each other.
pub fn export_plans_with_reserved(
    records: &[Value],
    folder: &Path,
    options: &ExportOptions,
    external_reserved: &mut HashSet<String>,
) -> Result<Vec<ExportPlan>> {
    let mut existing: HashSet<String> = HashSet::new();
    if folder.is_dir() {
        for entry in std::fs::read_dir(folder).map_err(|e| Error::Failed(Failure::io(&e)))? {
            let entry = entry.map_err(|e| Error::Failed(Failure::io(&e)))?;
            existing.insert(key(&entry.file_name().to_string_lossy()));
        }
    }
    let guard = options.build_guard(records, options.collision == CollisionPolicy::Overwrite);

    let folder_text = path_text(folder);
    let folder_resolved = resolved_path(folder).unwrap_or_else(|_| folder.to_path_buf());
    let folder_resolved_key = platform_path_key(&strip_verbatim_prefix(&folder_resolved));
    let sep = if cfg!(windows) { "\\" } else { "/" };
    let seq_start = i64::from(options.sequence_start.max(1));
    let mut batch_targets: HashSet<String> = HashSet::new();
    let mut plans = Vec::with_capacity(records.len());

    let resolved_child_key = |filename: &str| -> String {
        let joined = folder_resolved.join(filename);
        platform_path_key(&strip_verbatim_prefix(&joined))
    };

    let stays_in_folder = |filename: &str, dest: &str| -> bool {
        if filename.is_empty() || filename == "." || filename == ".." || filename.contains(['/', '\\', '\0']) {
            return false;
        }
        Path::new(dest).parent().is_some_and(|parent| {
            let p = resolved_path(parent).unwrap_or_else(|_| parent.to_path_buf());
            platform_path_key(&strip_verbatim_prefix(&p)) == folder_resolved_key
        })
    };

    let is_protected = |dest: &str, side_dest: &str| -> bool {
        let dp = Path::new(dest);
        if guard.is_protected_original(dp) || guard.is_protected_auxiliary(dp) {
            return true;
        }
        if options.format == "Original" {
            let sp = Path::new(side_dest);
            if guard.is_protected_original(sp) || guard.is_protected_sidecar(sp) || guard.is_protected_auxiliary(sp) {
                return true;
            }
        }
        false
    };

    for (idx, record) in records.iter().enumerate() {
        let path = crate::text_of(record, "path")?;
        let suffix = format_suffix(&options.format, path)?;
        let values = name_values_ext(record, &options.custom_text, &options.export_preset_name);
        let stem = file_stem_ext(&options.naming, &crate::pyutil::stem(path), seq_start + idx as i64, &values)?;

        match options.collision {
            CollisionPolicy::Rename => {
                let mut index = 1;
                let (name, side, dest, dest_key, side_key) = loop {
                    let name = safe_filename(&stem, &suffix, index);
                    let side = sidecar(&name);
                    let dest = path_str(&format!("{folder_text}{sep}{name}"));
                    let side_dest = path_str(&format!("{folder_text}{sep}{side}"));
                    let dest_key = resolved_child_key(&name);
                    let side_key = resolved_child_key(&side);
                    let name_taken = existing.contains(&key(&name))
                        || batch_targets.contains(&key(&name))
                        || external_reserved.contains(&dest_key);
                    let side_taken = options.format == "Original"
                        && (existing.contains(&key(&side))
                            || batch_targets.contains(&key(&side))
                            || external_reserved.contains(&side_key));
                    if !name_taken && !side_taken && !is_protected(&dest, &side_dest) {
                        break (name, side, dest, dest_key, side_key);
                    }
                    index += 1;
                };
                if !stays_in_folder(&name, &dest) {
                    plans.push(ExportPlan {
                        record: record.clone(),
                        destination: dest,
                        action: PlanAction::Refuse(PlanRefusal::PathEscape),
                    });
                    continue;
                }
                batch_targets.insert(key(&name));
                external_reserved.insert(dest_key);
                if options.format == "Original" {
                    batch_targets.insert(key(&side));
                    external_reserved.insert(side_key);
                }
                plans.push(ExportPlan { record: record.clone(), destination: dest, action: PlanAction::Write });
            }
            CollisionPolicy::Skip => {
                let name = safe_filename(&stem, &suffix, 1);
                let side = sidecar(&name);
                let dest = path_str(&format!("{folder_text}{sep}{name}"));
                let side_dest = path_str(&format!("{folder_text}{sep}{side}"));
                if !stays_in_folder(&name, &dest) {
                    plans.push(ExportPlan {
                        record: record.clone(),
                        destination: dest,
                        action: PlanAction::Refuse(PlanRefusal::PathEscape),
                    });
                    continue;
                }
                let dest_key = resolved_child_key(&name);
                let side_key = resolved_child_key(&side);
                let name_taken = existing.contains(&key(&name))
                    || batch_targets.contains(&key(&name))
                    || external_reserved.contains(&dest_key);
                let side_taken = options.format == "Original"
                    && (existing.contains(&key(&side))
                        || batch_targets.contains(&key(&side))
                        || external_reserved.contains(&side_key));
                let action = if name_taken || side_taken || is_protected(&dest, &side_dest) {
                    PlanAction::Skip
                } else {
                    batch_targets.insert(key(&name));
                    external_reserved.insert(dest_key);
                    if options.format == "Original" {
                        batch_targets.insert(key(&side));
                        external_reserved.insert(side_key);
                    }
                    PlanAction::Write
                };
                plans.push(ExportPlan { record: record.clone(), destination: dest, action });
            }
            CollisionPolicy::Overwrite => {
                let name = safe_filename(&stem, &suffix, 1);
                let side = sidecar(&name);
                let dest = path_str(&format!("{folder_text}{sep}{name}"));
                let side_dest = path_str(&format!("{folder_text}{sep}{side}"));
                let dest_key = resolved_child_key(&name);
                let side_key = resolved_child_key(&side);
                let action = if !stays_in_folder(&name, &dest)
                    || (options.format == "Original" && !stays_in_folder(&side, &side_dest))
                {
                    PlanAction::Refuse(PlanRefusal::PathEscape)
                } else if batch_targets.contains(&key(&name))
                    || (options.format == "Original" && batch_targets.contains(&key(&side)))
                {
                    PlanAction::Refuse(PlanRefusal::BatchCollision)
                } else if external_reserved.contains(&dest_key)
                    || (options.format == "Original" && external_reserved.contains(&side_key))
                {
                    PlanAction::Refuse(PlanRefusal::MultiPresetCollision)
                } else if options.format == "Original" {
                    match preflight_original_pair(Path::new(&dest), Path::new(&side_dest), Path::new(path), &guard) {
                        Ok((TargetDisposition::CreateNew, TargetDisposition::CreateNew)) => PlanAction::Write,
                        Ok(_) => PlanAction::Overwrite,
                        Err(refusal) => PlanAction::Refuse(PlanRefusal::Overwrite(refusal)),
                    }
                } else {
                    match preflight_file(Path::new(&dest), Some(Path::new(path)), &guard, false) {
                        Ok(TargetDisposition::CreateNew) => PlanAction::Write,
                        Ok(TargetDisposition::ReplaceVerified) => PlanAction::Overwrite,
                        Err(refusal) => PlanAction::Refuse(PlanRefusal::Overwrite(refusal)),
                    }
                };
                if matches!(action, PlanAction::Write | PlanAction::Overwrite) {
                    batch_targets.insert(key(&name));
                    external_reserved.insert(dest_key);
                    if options.format == "Original" {
                        batch_targets.insert(key(&side));
                        external_reserved.insert(side_key);
                    }
                }
                plans.push(ExportPlan { record: record.clone(), destination: dest, action });
            }
        }
    }
    Ok(plans)
}

/// Port of `photo_service.output_files`: compact file results (at most `limit`, then `more_files`).
pub fn output_files(outputs: &[Value], limit: usize) -> Value {
    let files: Vec<Value> = outputs
        .iter()
        .take(limit)
        .map(|o| {
            let path = text(get(o, "path"));
            json!({"id": get(o, "photo_id"), "name": crate::pyutil::name(&path), "path": get(o, "path"),
                   "w": o["size"][0], "h": o["size"][1], "bytes": get(o, "bytes")})
        })
        .collect();
    let mut result = json!({"files": files});
    if outputs.len() > limit {
        result["more_files"] = (outputs.len() - limit).into();
    }
    result
}

/// The export size limit: a long side, or a `(width, height, fit)` box (0 = no limit on that side).
#[derive(Clone, Debug, PartialEq)]
pub enum Longest {
    /// The long side (0 = the photo's own size).
    Side(i64),
    /// A box and its fit, `inside` or `cover`.
    Box(i64, i64, String),
}
impl Longest {
    fn truthy(&self) -> bool {
        !matches!(self, Self::Side(0))
    }
    /// The oracle's JSON form: an integer or `[width, height, fit]`.
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Array(a) if a.len() == 3 => {
                Some(Self::Box(a[0].as_i64()?, a[1].as_i64()?, a[2].as_str()?.to_owned()))
            }
            Value::Number(n) => Some(Self::Side(n.as_i64()?)),
            Value::Null => Some(Self::Side(0)),
            _ => None,
        }
    }
}

/// Port of `engine.export_longest` (copied): the long side the export resize gets for a photo of `(h, w)`.
pub fn export_longest(h: i64, w: i64, longest: &Longest) -> i64 {
    if w <= 0 || h <= 0 {
        return 1;
    }
    match longest {
        Longest::Side(n) => *n,
        Longest::Box(width, height, fit) => {
            let factors: Vec<f64> = [(*width, w), (*height, h)]
                .iter()
                .filter(|(limit, side)| *limit != 0 && *side > 0)
                .map(|(limit, side)| *limit as f64 / *side as f64)
                .collect();
            if factors.is_empty() {
                return w.max(h);
            }
            let cover = fit == "cover";
            let mut factor = factors[0];
            for f in &factors[1..] {
                if (cover && *f > factor) || (!cover && *f < factor) {
                    factor = *f;
                }
            }
            if !factor.is_finite() || factor <= 0.0 {
                return 1;
            }
            if factor >= 1.0 {
                return w.max(h);
            }
            let side = w.max(h) as f64 * factor;
            let value = if cover { (side - 1e-6).ceil() } else { (side + 1e-6).floor() };
            (value as i64).max(1)
        }
    }
}

/// `(width, height)` of a photo whose size the catalogue does not know.
pub type Probe<'a> = &'a mut dyn FnMut(&Value) -> std::result::Result<(i64, i64), Failure>;

type Outcome = (Option<Value>, Option<String>);

/// Port of `photo_service.planned_size`: dimensions after the same orientation, crop rounding and resize as
/// `engine.export_image`. `probe` gives `(width, height)` of a photo whose size the catalogue does not know
/// (the oracle loads it at 32 px).
pub fn planned_size(record: &Value, longest: &Longest, probe: Probe<'_>) -> Result<(i64, i64)> {
    let settings = get(record, "settings");
    let info = get(record, "info");
    let (width, height) = (get(info, "width"), get(info, "height"));
    let (mut w, mut h) = if !truthy(width) || !truthy(height) {
        probe(record).map_err(Error::Failed)?
    } else {
        (int_or_zero(width), int_or_zero(height))
    };
    if w <= 0 || h <= 0 {
        return Err(Error::Failed(Failure::new("ValueError", "invalid image dimensions")));
    }
    if int_or_zero(get(settings, "rotation")).rem_euclid(2) == 1 {
        std::mem::swap(&mut w, &mut h);
    }
    if let Some(crop) = get(settings, "crop").as_array().filter(|c| c.len() == 4) {
        let c: Vec<f64> = crop.iter().map(|v| v.as_f64().filter(|x| x.is_finite()).unwrap_or(0.0)).collect();
        let (wf, hf) = (w as f64, h as f64);
        let l = (w - 1).min(0.max(round_int(c[0] * wf)));
        let t = (h - 1).min(0.max(round_int(c[1] * hf)));
        let r = (l + 1).max(w.min(round_int(c[2] * wf)));
        let b = (t + 1).max(h.min(round_int(c[3] * hf)));
        w = (r - l).max(1);
        h = (b - t).max(1);
    }
    let side = if longest.truthy() { export_longest(h, w, longest) } else { w.max(h) };
    let factor = (side as f64 / w.max(h) as f64).min(1.0);
    Ok((1.max(round_int(w as f64 * factor)), 1.max(round_int(h as f64 * factor))))
}

/// Port of `photo_service.export_records`'s options (the keyword arguments of the oracle).
#[derive(Clone)]
pub struct ExportOptions {
    /// `format` (`JPEG`, `PNG`, …, or `Original`).
    pub format: String,
    /// `quality`.
    pub quality: i64,
    /// Select lossless JXL encoding.
    pub jxl_lossless: bool,
    /// Use eight-bit JXL samples.
    pub jxl_8bit: bool,
    /// `longest`.
    pub longest: Longest,
    /// `color_space`.
    pub color_space: String,
    /// `keep_metadata`.
    pub keep_metadata: bool,
    /// `naming`.
    pub naming: String,
    /// `grayscale`.
    pub grayscale: bool,
    /// `dither`.
    pub dither: bool,
    /// Lossless TIFF compression for 8- and 16-bit TIFF exports.
    pub tiff_compression: TiffCompression,
    /// Optional maximum JPEG file size in KiB (`1 KiB = 1024 bytes`).
    pub max_file_size_kb: Option<u32>,
    /// Post-resize output sharpening (off by default).
    pub output_sharpen: OutputSharpen,
    /// Colour-managed text or PNG-with-alpha watermark (off by default).
    pub watermark: Watermark,
    /// Custom text for the `{custom}` naming token.
    pub custom_text: String,
    /// Starting sequence number for `{n}` / `{n:0Nd}` (default 1).
    pub sequence_start: u32,
    /// Filename collision policy (`Rename` by default; `Overwrite` requires explicit choice).
    pub collision: CollisionPolicy,
    /// Active export preset name for the `{export_preset}` naming token.
    pub export_preset_name: String,
    /// Platform path keys of original photos that must never be overwritten.
    pub protected_originals: HashSet<String>,
    /// Receipt store used to verify unchanged earlier exports and record newly written exports.
    pub receipts: Option<Arc<dyn ReceiptStore>>,
}

impl std::fmt::Debug for ExportOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportOptions")
            .field("format", &self.format)
            .field("quality", &self.quality)
            .field("jxl_lossless", &self.jxl_lossless)
            .field("jxl_8bit", &self.jxl_8bit)
            .field("longest", &self.longest)
            .field("color_space", &self.color_space)
            .field("keep_metadata", &self.keep_metadata)
            .field("naming", &self.naming)
            .field("grayscale", &self.grayscale)
            .field("dither", &self.dither)
            .field("tiff_compression", &self.tiff_compression)
            .field("max_file_size_kb", &self.max_file_size_kb)
            .field("output_sharpen", &self.output_sharpen)
            .field("watermark", &self.watermark)
            .field("custom_text", &self.custom_text)
            .field("sequence_start", &self.sequence_start)
            .field("collision", &self.collision)
            .field("export_preset_name", &self.export_preset_name)
            .field("protected_originals", &self.protected_originals.len())
            .field("has_receipts", &self.receipts.is_some())
            .finish()
    }
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: "JPEG".into(),
            quality: 95,
            jxl_lossless: false,
            jxl_8bit: false,
            longest: Longest::Side(0),
            color_space: "sRGB".into(),
            keep_metadata: false,
            naming: "{stem}_grainy".into(),
            grayscale: true,
            dither: true,
            tiff_compression: TiffCompression::None,
            max_file_size_kb: None,
            output_sharpen: OutputSharpen::default(),
            watermark: Watermark::default(),
            custom_text: String::new(),
            sequence_start: 1,
            collision: CollisionPolicy::Rename,
            export_preset_name: String::new(),
            protected_originals: HashSet::new(),
            receipts: None,
        }
    }
}

impl ExportOptions {
    /// Construct service export options from the shared [`ExportSpec`].
    pub fn from_spec(
        spec: &ExportSpec,
        export_preset_name: impl Into<String>,
        protected_originals: HashSet<String>,
    ) -> Self {
        Self {
            format: spec.format.clone(),
            quality: i64::from(spec.quality),
            jxl_lossless: spec.jxl_lossless,
            jxl_8bit: spec.jxl_8bit,
            longest: Longest::Side(i64::from(spec.longest)),
            color_space: spec.color_space.clone(),
            keep_metadata: spec.keep_metadata,
            naming: spec.naming.clone(),
            grayscale: spec.grayscale,
            dither: spec.dither,
            tiff_compression: spec.tiff_compression,
            max_file_size_kb: spec.max_file_size_kb,
            output_sharpen: spec.output_sharpen,
            watermark: spec.watermark.clone(),
            custom_text: spec.custom_text.clone(),
            sequence_start: spec.sequence_start,
            collision: spec.collision,
            export_preset_name: export_preset_name.into(),
            protected_originals,
            receipts: None,
        }
    }

    /// Build the shared [`OverwriteGuard`] protecting all catalog originals, batch sources, their
    /// sidecars, and any active image watermark PNG.
    pub fn build_guard(&self, records: &[Value], allow_replace: bool) -> Arc<OverwriteGuard> {
        let mut protected_originals = self.protected_originals.clone();
        let mut protected_sidecars = HashSet::new();
        for orig in &self.protected_originals {
            protected_sidecars.insert(safe_sidecar_path_key(Path::new(orig)));
        }
        for record in records {
            if let Ok(src) = crate::text_of(record, "path") {
                let p = Path::new(src);
                insert_protected_path(&mut protected_originals, p);
                insert_protected_path(&mut protected_sidecars, &with_xmp_extension(p));
            }
        }
        let mut protected_auxiliary = HashSet::new();
        if self.watermark.kind == WatermarkKind::Image && !self.watermark.image_path.trim().is_empty() {
            insert_protected_path(&mut protected_auxiliary, Path::new(self.watermark.image_path.trim()));
        }
        Arc::new(OverwriteGuard::new(
            protected_originals,
            protected_sidecars,
            protected_auxiliary,
            allow_replace,
            self.receipts.clone(),
        ))
    }
}

/// One `engine.export_image` call.
#[derive(Debug)]
pub struct ExportJob<'a> {
    /// The catalogue record (`path`, `settings`, `user_metadata`, `keywords`).
    pub record: &'a Value,
    /// The new file.
    pub destination: &'a Path,
    /// The options; `longest` `None` stands for the oracle's `longest or None`.
    pub options: &'a ExportOptions,
    /// `longest or None`.
    pub longest: Option<&'a Longest>,
    /// Shared overwrite safety guard enforced as close to the file replace as possible.
    pub guard: Arc<OverwriteGuard>,
    /// Optional cooperative cancel flag checked during render and immediately before file replace.
    pub cancel: Option<&'a AtomicBool>,
}

/// What [`export_records`] needs from the codecs: write one new file and give its `(width, height)`.
pub trait Exporter: Sync {
    /// `engine.export_image(path, destination, settings, format, quality, longest, color_space, keep_metadata,
    /// user_metadata, keywords, grayscale=, dither=)`.
    fn export_image(&self, job: &ExportJob<'_>) -> std::result::Result<Value, Failure>;
    /// `quick_export.copy_original(record, destination)` for the `Original` format.
    fn copy_original(&self, record: &Value, destination: &Path) -> std::result::Result<Value, Failure>;
    /// Copy original file + `.xmp` sidecar enforcing [`OverwriteGuard`] and cooperative `cancel`.
    fn copy_original_with_guard(
        &self,
        record: &Value,
        destination: &Path,
        guard: &OverwriteGuard,
        cancel: Option<&AtomicBool>,
    ) -> std::result::Result<Value, Failure> {
        if guard.allow_replace {
            return Err(Failure::new("OverwriteRefused", OverwriteRefusal::OverwriteNotAllowed.english_message()));
        }
        let _ = cancel;
        self.copy_original(record, destination)
    }
    /// Optional per-worker wrapper used by parallel batch exports to scope thread pools and reusable
    /// per-worker scratch buffers to the worker thread's lifetime.
    fn run_worker(&self, active_workers: usize, work: &mut (dyn FnMut() + Send)) {
        let _ = active_workers;
        work();
    }
}

fn estimated_work(record: &Value) -> u64 {
    let info = get(record, "info");
    let w = int_or_zero(get(info, "width")).max(0) as u64;
    let h = int_or_zero(get(info, "height")).max(0) as u64;
    let path = text(get(record, "path"));
    let base =
        if w > 0 && h > 0 { w.saturating_mul(h) } else { std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) };
    let is_xtrans =
        Path::new(&path).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("raf"));
    if is_xtrans {
        base.saturating_mul(2)
    } else {
        base
    }
}

/// Port of `photo_service.export_records`: export new files with their sizes and bytes. `workers` is
/// `quick_export.export_concurrency(records)` (photos exported at once; results keep the plans' order).
/// `english`: English failures for the AI connection, `str(error)` otherwise.
#[allow(clippy::too_many_arguments)]
pub fn export_records(
    records: &[Value],
    folder: &Path,
    options: &ExportOptions,
    cancel: Option<&AtomicBool>,
    progress: Option<&(dyn Fn(usize) + Sync)>,
    exporter: &dyn Exporter,
    english: bool,
    workers: usize,
) -> Result<Value> {
    export_records_with_reserved(
        records,
        folder,
        options,
        cancel,
        progress,
        exporter,
        english,
        workers,
        &mut HashSet::new(),
    )
}

#[allow(clippy::too_many_arguments)]
fn export_records_with_reserved(
    records: &[Value],
    folder: &Path,
    options: &ExportOptions,
    cancel: Option<&AtomicBool>,
    progress: Option<&(dyn Fn(usize) + Sync)>,
    exporter: &dyn Exporter,
    english: bool,
    workers: usize,
    external_reserved: &mut HashSet<String>,
) -> Result<Value> {
    let plans = export_plans_with_reserved(records, folder, options, external_reserved)?;
    let write_guard = options.build_guard(records, false);
    let replace_guard = options.build_guard(records, true);
    let state = Mutex::new((0usize, 0usize)); // done, skipped
    let one = |plan: &ExportPlan| -> Outcome {
        let record = &plan.record;
        let destination = &plan.destination;
        let finish = || {
            if let Some(p) = progress {
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                s.0 += 1;
                p(s.0);
            }
        };
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            state.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
            finish();
            return (None, None);
        }
        let guard = match &plan.action {
            PlanAction::Skip => {
                state.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
                finish();
                return (None, None);
            }
            PlanAction::Refuse(refusal) => {
                finish();
                return (None, Some(format!("{}: {}", text(get(record, "name")), refusal.message(english))));
            }
            PlanAction::Write => write_guard.clone(),
            PlanAction::Overwrite => replace_guard.clone(),
        };
        let path = Path::new(destination);
        let result = if options.format == "Original" {
            exporter.copy_original_with_guard(record, path, &guard, cancel)
        } else {
            let job = ExportJob {
                record,
                destination: path,
                options,
                longest: options.longest.truthy().then_some(&options.longest),
                guard,
                cancel,
            };
            exporter.export_image(&job)
        };
        let out = match result {
            Ok(size) => {
                let bytes = std::fs::metadata(path).map(|m| Value::from(m.len())).unwrap_or(Value::Null);
                let signature = grainy_catalog::settings(get(record, "settings"))
                    .and_then(|s| grainy_catalog::workflow::edit_signature(&s));
                match signature {
                    Ok(signature) => (
                        Some(json!({"path": destination, "size": size, "bytes": bytes, "photo_id": get(record, "id"),
                                    "edit_signature": signature})),
                        None,
                    ),
                    Err(error) => {
                        let failure = Failure::new("ValueError", error.to_string());
                        (None, Some(failure_text(record, &failure, english)))
                    }
                }
            }
            Err(failure) if failure.kind == "Cancelled" => {
                state.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
                (None, None)
            }
            Err(failure) => (None, Some(failure_text(record, &failure, english))),
        };
        finish();
        out
    };
    let results: Vec<Outcome> = if workers <= 1 || plans.len() < 2 {
        plans.iter().map(one).collect()
    } else {
        let active_workers = workers.min(plans.len());
        // Schedule heaviest photos (largest megapixel count / X-Trans RAW) first so slow jobs
        // overlap with the batch instead of creating a single-threaded tail; slots preserve plan order.
        let mut order: Vec<usize> = (0..plans.len()).collect();
        order.sort_by(|&a, &b| {
            estimated_work(&plans[b].record).cmp(&estimated_work(&plans[a].record)).then_with(|| a.cmp(&b))
        });
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<Mutex<Option<Outcome>>> = plans.iter().map(|_| Mutex::new(None)).collect();
        std::thread::scope(|scope| {
            for _ in 0..active_workers {
                scope.spawn(|| {
                    exporter.run_worker(active_workers, &mut || loop {
                        let k = next.fetch_add(1, Ordering::SeqCst);
                        let Some(&i) = order.get(k) else { break };
                        let r = one(&plans[i]);
                        *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
                    });
                });
            }
        });
        slots.into_iter().map(|s| s.into_inner().unwrap_or_else(|e| e.into_inner()).unwrap_or((None, None))).collect()
    };
    let skipped = state.lock().unwrap_or_else(|e| e.into_inner()).1;
    let outputs: Vec<Value> = results.iter().filter_map(|(o, _)| o.clone()).collect();
    let failures: Vec<Value> = results.iter().filter_map(|(_, f)| f.clone().map(Value::String)).collect();
    Ok(json!({"outputs": outputs, "failures": failures, "skipped": skipped}))
}

/// Run one or more `(folder, ExportOptions)` batches over `records` in a single export run
/// (multi-preset export), reporting cumulative progress across all batches and preventing two
/// presets from overwriting each other's output within the same run.
#[allow(clippy::too_many_arguments)]
pub fn export_batches(
    records: &[Value],
    batches: &[(PathBuf, ExportOptions)],
    cancel: Option<&AtomicBool>,
    progress: Option<&(dyn Fn(usize) + Sync)>,
    exporter: &dyn Exporter,
    english: bool,
    workers: usize,
) -> Result<Value> {
    if batches.is_empty() {
        return Ok(json!({"outputs": [], "failures": [], "skipped": 0}));
    }
    if batches.len() == 1 {
        let (folder, options) = &batches[0];
        return export_records(records, folder, options, cancel, progress, exporter, english, workers);
    }
    let mut all_outputs: Vec<Value> = Vec::new();
    let mut all_failures: Vec<Value> = Vec::new();
    let mut total_skipped = 0usize;
    let mut external_reserved: HashSet<String> = HashSet::new();
    for (idx, (folder, options)) in batches.iter().enumerate() {
        let base = idx * records.len();
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            total_skipped += records.len();
            if let Some(p) = progress {
                p(base + records.len());
            }
            continue;
        }
        std::fs::create_dir_all(folder).map_err(|e| Error::Failed(Failure::io(&e)))?;
        let step = move |done: usize| {
            if let Some(p) = progress {
                p(base + done);
            }
        };
        let sub = export_records_with_reserved(
            records,
            folder,
            options,
            cancel,
            progress.map(|_| &step as &(dyn Fn(usize) + Sync)),
            exporter,
            english,
            workers,
            &mut external_reserved,
        )?;
        if let Some(arr) = sub.get("outputs").and_then(Value::as_array) {
            all_outputs.extend(arr.iter().cloned());
        }
        if let Some(arr) = sub.get("failures").and_then(Value::as_array) {
            all_failures.extend(arr.iter().cloned());
        }
        total_skipped += sub.get("skipped").and_then(Value::as_u64).unwrap_or(0) as usize;
    }
    Ok(json!({"outputs": all_outputs, "failures": all_failures, "skipped": total_skipped}))
}

fn failure_text(record: &Value, failure: &Failure, english: bool) -> String {
    let detail = if english {
        if failure.kind == "OverwriteRefused"
            || failure.message.starts_with("JPEG file-size limit")
            || failure.message.starts_with("cannot overwrite")
            || failure.message.starts_with("watermark ")
        {
            format!("could not export: {}", failure.message)
        } else {
            format!("could not export: {}", english_error(failure))
        }
    } else {
        failure.message.clone()
    };
    format!("{}: {detail}", text(get(record, "name")))
}
