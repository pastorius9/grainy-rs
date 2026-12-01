//! Resolve the Develop starting point of a RAW photo purely from its stored camera information,
//! recorded rule names and current RAW default rules. Never store a duplicate copy in the library,
//! and never read a RAW file on the interface thread.

use std::collections::HashMap;
use std::sync::Mutex;

use super::*;
use grainy_raw::raw_defaults;

/// Whether a DNG file is linear or mosaic, when not stored in `photos.metadata`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DngKind {
    /// Background read or preview decode has not reported yet.
    Pending,
    /// Identified from the DNG header (`true` = linear DNG, `false` = mosaic DNG).
    Known(bool),
    /// The original file is missing on disk.
    Missing,
    /// The original file exists on disk, but its DNG header could not be read.
    Unreadable,
}

type Fingerprint = (u64, u64);

fn dng_cache() -> &'static Mutex<HashMap<(PathBuf, Fingerprint), bool>> {
    static CACHE: std::sync::OnceLock<Mutex<HashMap<(PathBuf, Fingerprint), bool>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn fingerprint_of_map(info: &Map<String, Value>) -> Option<Fingerprint> {
    let fp = info.get("file_fingerprint")?;
    Some((fp.get("size")?.as_u64()?, fp.get("mtime_ns")?.as_u64()?))
}

pub(crate) fn fingerprint_of(info: &Value) -> Option<Fingerprint> {
    fingerprint_of_map(info.as_object()?)
}

pub(crate) fn remember_dng_linear(path: &Path, fingerprint: Option<Fingerprint>, linear: bool) {
    let Some(fingerprint) = fingerprint else { return };
    let mut cache = dng_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= 4096 {
        cache.clear();
    }
    cache.insert((path.to_path_buf(), fingerprint), linear);
}

pub(crate) fn cached_dng_linear(path: &Path, fingerprint: Option<Fingerprint>) -> Option<bool> {
    let fingerprint = fingerprint?;
    let cache = dng_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.get(&(path.to_path_buf(), fingerprint)).copied()
}

fn probe_dng_file(path: &Path) -> DngKind {
    match raw_defaults::dng_linear_kind(path) {
        Some(linear) => DngKind::Known(linear),
        None => match std::fs::metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => DngKind::Missing,
            _ if !path.exists() => DngKind::Missing,
            _ => DngKind::Unreadable,
        },
    }
}

/// Asynchronous DNG kind lookup for legacy rows that lack `linear_raw` in their stored camera info.
/// A single worker keeps slow drives off both the UI thread and the image-processing pool.
/// Dropped requests skip queued disk reads.
#[derive(Clone, Debug)]
pub(crate) struct DngExposure {
    path: PathBuf,
    fingerprint: Option<Fingerprint>,
    kind: Arc<std::sync::OnceLock<DngKind>>,
    linear: f64,
    mosaic: f64,
}

impl DngExposure {
    pub(crate) fn probe(path: &Path, fingerprint: Option<Fingerprint>, linear: f64, mosaic: f64) -> Self {
        type Request = (PathBuf, Option<Fingerprint>, std::sync::Weak<std::sync::OnceLock<DngKind>>);
        static QUEUE: std::sync::OnceLock<std::sync::mpsc::Sender<Request>> = std::sync::OnceLock::new();
        let queue = QUEUE.get_or_init(|| {
            let (send, recv) = std::sync::mpsc::channel::<Request>();
            let _ = std::thread::Builder::new().name("raw-import-kind".into()).spawn(move || {
                for (path, fingerprint, request) in recv {
                    if let Some(result) = request.upgrade() {
                        if result.get().is_some() {
                            continue;
                        }
                        let kind = probe_dng_file(&path);
                        if let DngKind::Known(is_linear) = kind {
                            remember_dng_linear(&path, fingerprint, is_linear);
                        }
                        let _ = result.set(kind);
                    }
                }
            });
            send
        });
        let kind = Arc::new(std::sync::OnceLock::new());
        if queue.send((path.to_owned(), fingerprint, Arc::downgrade(&kind))).is_err() {
            let _ = kind.set(DngKind::Unreadable);
        }
        Self { path: path.to_owned(), fingerprint, kind, linear, mosaic }
    }

    #[cfg(test)]
    pub(crate) fn with_slot(path: PathBuf, kind: Arc<std::sync::OnceLock<DngKind>>, linear: f64, mosaic: f64) -> Self {
        Self { path, fingerprint: None, kind, linear, mosaic }
    }

    pub(crate) fn state(&self) -> DngKind {
        self.kind.get().copied().unwrap_or(DngKind::Pending)
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.kind.get().is_none()
    }

    pub(crate) fn exposure(&self) -> Option<f64> {
        match self.state() {
            DngKind::Known(true) => Some(self.linear),
            DngKind::Known(false) => Some(self.mosaic),
            DngKind::Pending | DngKind::Missing | DngKind::Unreadable => None,
        }
    }

    pub(crate) fn resolve_known(&self, linear: bool) {
        remember_dng_linear(&self.path, self.fingerprint, linear);
        let _ = self.kind.set(DngKind::Known(linear));
    }

    pub(crate) fn reprobe(&self) -> Self {
        Self::probe(&self.path, self.fingerprint, self.linear, self.mosaic)
    }
}

pub(super) struct Start {
    pub settings: Settings,
    pub pending: Option<DngExposure>,
}

const RULE_NOTE_PREFIX: &str = "RAW 기본값: ";

fn resolve_for_info(info: &Value, path: &Path, rules: &[Value], force_enabled: bool) -> Result<Settings, String> {
    let run = |rules: &[Value]| raw_defaults::resolve(info, rules, Some(path), None).map_err(err);
    if rules.is_empty() {
        return run(&[]).map(|(settings, _)| settings);
    }
    if !force_enabled {
        return run(rules).or_else(|_| run(&[])).map(|(settings, _)| settings);
    }
    // Prefer an enabled matching rule when names collide; otherwise honor the named rule
    // even if it was later turned off for future imports, because it still exists.
    if let Ok((settings, notes)) = run(rules) {
        if notes.iter().any(|note| note.starts_with(RULE_NOTE_PREFIX)) {
            return Ok(settings);
        }
    }
    let forced: Vec<Value> = rules
        .iter()
        .cloned()
        .map(|mut rule| {
            rule["enabled"] = true.into();
            rule
        })
        .collect();
    run(&forced).or_else(|_| run(&[])).map(|(settings, _)| settings)
}

pub(super) fn read(catalog: &Catalog, row: &Value) -> Result<Option<Start>, String> {
    let path = Path::new(row["path"].as_str().unwrap_or_default());
    if !crate::commands::raw::is_raw_path(path) {
        return Ok(None);
    }
    let info = &row["info"];
    let notes = info["raw_default_applied"].as_array();
    let (rules, force_enabled) = match notes {
        Some(notes) => {
            let named = notes.iter().any(|n| n.as_str().is_some_and(|s| s.starts_with(RULE_NOTE_PREFIX)));
            if !named {
                (Vec::new(), false)
            } else {
                let saved = catalog.preference("raw_defaults_v1", Value::Null).map_err(err)?;
                let matched: Vec<Value> = saved
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|rule| {
                        let note = format!("{RULE_NOTE_PREFIX}{}", rule["name"].as_str().unwrap_or_default());
                        notes.iter().any(|n| n.as_str() == Some(note.as_str()))
                    })
                    .cloned()
                    .collect();
                (matched, true)
            }
        }
        None => {
            // No `raw_default_applied` record (e.g. opened by an older build whose metadata refresh
            // cleared it, or imported from Lightroom): match the import code's current enabled rules.
            let saved = catalog.preference("raw_defaults_v1", Value::Null).map_err(err)?;
            (saved.as_array().cloned().unwrap_or_default(), false)
        }
    };

    let resolve = |info: &Value| resolve_for_info(info, path, &rules, force_enabled);
    let is_dng = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"));
    if !is_dng || info.get("linear_raw").and_then(Value::as_bool).is_some() {
        return Ok(Some(Start { settings: resolve(info)?, pending: None }));
    }

    let mosaic = resolve(info)?;
    let mut linear_info = info.clone();
    linear_info["linear_raw"] = true.into();
    let linear = resolve(&linear_info)?;
    if crate::state::settings_eq(&mosaic, &linear) {
        return Ok(Some(Start { settings: mosaic, pending: None }));
    }

    let fingerprint = fingerprint_of(info);
    if let Some(is_linear) = cached_dng_linear(path, fingerprint) {
        return Ok(Some(Start { settings: if is_linear { linear } else { mosaic }, pending: None }));
    }
    let probe = DngExposure::probe(path, fingerprint, linear.f64("exposure"), mosaic.f64("exposure"));
    Ok(Some(Start { settings: mosaic, pending: Some(probe) }))
}

/// Plain error message when a RAW photo's unknown DNG kind cannot be read from disk.
pub(crate) fn unavailable_message(kind: DngKind) -> &'static str {
    match kind {
        DngKind::Missing => "원본 파일이 없어 RAW 기본 보정으로 초기화할 수 없습니다.",
        _ => "원본 파일을 읽을 수 없어 RAW 기본 보정으로 초기화할 수 없습니다.",
    }
}
