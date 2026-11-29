//! Automatic values (`photo_service` "automatic values", worker thread): the per-photo loop of the batch auto
//! tone/colour/negative commands. Loading pixels and the maths are injected.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{json, Value};

use crate::pyutil::get;
use crate::targets::{access, Access};
use crate::{object, Error, Failure, Result};

/// Port of `photo_service.reason`: why one photo could not be read or computed, in English.
pub fn reason(error: &Error, path: &str) -> String {
    match access(path) {
        Access::Missing => "original missing and no offline preview".into(),
        Access::Denied => "Grainy may not read the original (system permission)".into(),
        Access::Present => {
            if matches!(error, Error::OriginalChanged(_)) {
                "the original changed while it was read".into()
            } else {
                format!("could not read or compute ({})", error.python_name())
            }
        }
    }
}

/// What `auto_values` needs from the engine: the source pixels of a photo and the automatic values for them.
pub trait AutoSource {
    /// The loaded source (the oracle's 720-pixel float image).
    type Image;
    /// The computed value for one photo.
    type Value;
    /// `engine.load_image(path, 720, settings['working_space'], raw_options=settings)` (or the window's loader).
    fn load(&mut self, record: &Value, path: &Path) -> std::result::Result<Self::Image, Failure>;
    /// `preview_store.load_offline(directory, record['id'], settings)` for an original that is not present.
    fn offline(&mut self, record: &Value) -> std::result::Result<Self::Image, Failure>;
    /// `compute(resize_float(source, 720), settings)`.
    fn compute(&mut self, image: Self::Image, settings: &Value) -> std::result::Result<Self::Value, Failure>;
    /// `preview_store.signature(path)`: changes when the original changes.
    fn signature(&mut self, path: &Path) -> Option<Value> {
        grainy_catalog::preview::signature(path)
    }
}

/// `(values, errors)` of [`auto_values`]: `values` is `None` when cancelled.
pub type AutoValues<T> = (Option<Vec<Option<T>>>, Vec<Value>);

/// Port of `photo_service.auto_values`: the computed value of every record, as the menus' batch auto tone does.
/// `strict` lets the first failure through; otherwise that photo gets `None` and an `{id, error}`.
pub fn auto_values<S: AutoSource>(
    records: &[Value],
    source: &mut S,
    cancel: Option<&AtomicBool>,
    mut progress: Option<&mut dyn FnMut(usize)>,
    strict: bool,
) -> Result<AutoValues<S::Value>> {
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::SeqCst));
    let (mut values, mut errors) = (Vec::new(), Vec::new());
    for (index, record) in records.iter().enumerate() {
        if cancelled() {
            return Ok((None, errors));
        }
        let settings = get(record, "settings");
        let path_text = crate::text_of(record, "path")?;
        let path = Path::new(path_text);
        let result = (|| -> std::result::Result<S::Value, Error> {
            let image = if access(path_text) == Access::Present {
                let before = source.signature(path);
                let image = source.load(record, path).map_err(Error::Failed)?;
                if source.signature(path) != before {
                    return Err(Error::OriginalChanged("원본이 변경되었습니다.".into()));
                }
                image
            } else {
                source.offline(record).map_err(Error::Failed)?
            };
            source.compute(image, settings).map_err(Error::Failed)
        })();
        match result {
            Ok(v) => values.push(Some(v)),
            Err(error) => {
                if strict {
                    return Err(error);
                }
                values.push(None);
                errors.push(json!({"id": get(record, "id"), "error": reason(&error, path_text)}));
            }
        }
        if let Some(p) = progress.as_mut() {
            p(index + 1);
        }
    }
    if cancelled() {
        return Ok((None, errors));
    }
    Ok((Some(values), errors))
}

/// Compute independent tone and colour values with a bounded number of live RAW decodes.
/// Report results, errors and progress in selection order. The caller writes the completed batch.
pub fn batch_auto_values<S: AutoSource + Clone + Send>(
    kind: AutoKind,
    records: &[Value],
    source: &mut S,
    cancel: Option<&AtomicBool>,
    mut progress: Option<&mut dyn FnMut(usize)>,
    strict: bool,
) -> Result<AutoValues<S::Value>>
where
    S::Value: Send,
{
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let lanes = (threads / 4).clamp(1, 4);
    if !matches!(kind, AutoKind::Tone | AutoKind::Color) || records.len() <= 1 || lanes == 1 {
        return auto_values(records, source, cancel, progress, strict);
    }
    let mut values = Vec::with_capacity(records.len());
    let mut errors = Vec::new();
    for batch in records.chunks(lanes) {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Ok((None, errors));
        }
        let completed = std::thread::scope(|scope| -> Result<bool> {
            let handles: Vec<_> = batch
                .iter()
                .map(|record| {
                    let mut lane = S::clone(source);
                    scope.spawn(move || auto_values(std::slice::from_ref(record), &mut lane, cancel, None, strict))
                })
                .collect();
            for handle in handles {
                if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    return Ok(false);
                }
                let (one, failed) = handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
                errors.extend(failed);
                let Some(one) = one else { return Ok(false) };
                values.extend(one);
                if let Some(update) = progress.as_mut() {
                    update(values.len());
                }
            }
            Ok(true)
        })?;
        if !completed || cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Ok((None, errors));
        }
    }
    Ok((Some(values), errors))
}

/// The kinds of `photo_service.auto_job`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoKind {
    /// `engine.auto_tone_settings`.
    Tone,
    /// `auto_color.auto_color_settings(source, settings, amount)`.
    Color,
    /// `negative.converted` then `{'status': 'applied'}`.
    Negative,
    /// `negative.sample`, combined later with `negative.converted_together`.
    Roll,
}
impl AutoKind {
    /// The oracle's kind string; `ValueError(kind)` for any other.
    pub fn parse(kind: &str) -> Result<Self> {
        Ok(match kind {
            "tone" => Self::Tone,
            "color" => Self::Color,
            "negative" => Self::Negative,
            "roll" => Self::Roll,
            other => return Err(Error::Value(other.into())),
        })
    }
}

/// Port of the record half of `photo_service.auto_job`: the records to load. Negatives and rolls are loaded as
/// negatives (`negative: true`), so camera RAW files arrive in the camera's own colours. The compute half is the
/// engine's function for the kind.
pub fn auto_records(kind: AutoKind, records: &[Value]) -> Result<Vec<Value>> {
    if matches!(kind, AutoKind::Tone | AutoKind::Color) {
        return Ok(records.to_vec());
    }
    records
        .iter()
        .map(|r| {
            let mut record = object(r)?.clone();
            let mut settings = object(get(r, "settings"))?.clone();
            settings.insert("negative".into(), Value::Bool(true));
            record.insert("settings".into(), Value::Object(settings));
            Ok(Value::Object(record))
        })
        .collect()
}

#[cfg(test)]
mod batch_tests {
    use super::*;

    #[derive(Clone)]
    struct IdSource;
    impl AutoSource for IdSource {
        type Image = i64;
        type Value = i64;
        fn load(&mut self, record: &Value, _: &Path) -> std::result::Result<i64, Failure> {
            self.offline(record)
        }
        fn offline(&mut self, record: &Value) -> std::result::Result<i64, Failure> {
            match record["id"].as_i64().unwrap() {
                3 => Err(Failure::new("ValueError", "missing test packet")),
                id => Ok(id),
            }
        }
        fn compute(&mut self, image: i64, _: &Value) -> std::result::Result<i64, Failure> {
            Ok(image)
        }
    }

    #[test]
    fn ordered_batch_preserves_errors_and_stops_reporting_when_cancelled() {
        let path = std::env::temp_dir().join(format!("grainy-auto-test-{}", std::process::id()));
        let records: Vec<_> = (1..10).rev().map(|id| json!({"id":id, "path":path, "settings":{}})).collect();
        let expected = auto_values(&records, &mut IdSource, None, None, false).unwrap();
        let actual = batch_auto_values(AutoKind::Tone, &records, &mut IdSource, None, None, false).unwrap();
        assert_eq!(actual, expected);

        let cancel = AtomicBool::new(false);
        let mut progress = Vec::new();
        let mut stop = |n| {
            progress.push(n);
            cancel.store(true, Ordering::SeqCst);
        };
        let (values, _) =
            batch_auto_values(AutoKind::Color, &records, &mut IdSource, Some(&cancel), Some(&mut stop), true).unwrap();
        assert!(values.is_none());
        assert_eq!(progress, [1]);
    }
}
