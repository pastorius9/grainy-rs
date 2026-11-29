//! A bounded process-local cache of exact 720px RAW sources for library Auto commands.
//! The two resizes start from the same compatible half-size decode, before any development.
use super::{load_photo, load_preview, Loaded, Photo, Result};
use grainy_core::Settings;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const AUTO_SIZE: usize = 720;
const PIXEL_BUDGET: usize = 192 * 1024 * 1024;
const MAX_ENTRIES: usize = 64;

#[derive(PartialEq)]
struct Key {
    path: PathBuf,
    extension: String,
    native: bool,
    prophoto: bool,
}

impl Key {
    fn new(path: &Path, settings: &Settings) -> Option<Self> {
        let extension = super::extension(path);
        if !super::RAW_EXTENSIONS.contains(&extension.as_str()) || !path.is_file() {
            return None;
        }
        Some(Self {
            path: path.canonicalize().ok()?,
            extension,
            native: grainy_raw::rawcolor::enabled(settings),
            prophoto: settings.str("working_space") == "ProPhoto",
        })
    }
}

struct Entry {
    key: Key,
    hash: [u8; 32],
    photo: Arc<Photo>,
    pixel_bytes: usize,
}

static SOURCES: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

fn content_hash(path: &Path) -> Option<[u8; 32]> {
    let mut reader = BufReader::with_capacity(256 * 1024, File::open(path).ok()?);
    let mut hash = Sha256::new();
    loop {
        let chunk = reader.fill_buf().ok()?;
        if chunk.is_empty() {
            break;
        }
        hash.update(chunk);
        let size = chunk.len();
        reader.consume(size);
    }
    Some(hash.finalize().into())
}

/// Return the canonical import thumbnail source. Retain an independently resized analysis
/// source only when the original bytes stayed stable throughout the decode.
pub fn import_source(path: &Path, settings: &Settings) -> Result<Loaded> {
    let Some(key) = Key::new(path, settings) else { return load_photo(path, Some(240), settings) };
    let Some(hash) = content_hash(path) else { return load_photo(path, Some(240), settings) };
    if SOURCES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|entry| entry.key == key && entry.hash == hash)
    {
        return load_photo(path, Some(240), settings);
    }
    let (loaded, seed) = load_preview(path, 240, AUTO_SIZE, settings)?;
    let Some(seed) = seed else { return Ok(loaded) };
    // The visible source has the seed's calibration. Large gain maps use the ordinary loader.
    if matches!(&loaded.photo, Photo::Camera(c) if c.raw_info().gain_table_map.is_some())
        || content_hash(path) != Some(hash)
    {
        return Ok(loaded);
    }
    let Ok(photo) = seed.finish() else { return Ok(loaded) };
    remember(key, hash, Arc::new(photo));
    Ok(loaded)
}

fn remember(key: Key, hash: [u8; 32], photo: Arc<Photo>) {
    let pixel_bytes = photo.pixels().len() * std::mem::size_of::<f32>();
    let mut cache = SOURCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.retain(|entry| entry.key != key);
    cache.push_back(Entry { key, hash, photo, pixel_bytes });
    let mut bytes: usize = cache.iter().map(|entry| entry.pixel_bytes).sum();
    while bytes > PIXEL_BUDGET || cache.len() > MAX_ENTRIES {
        bytes -= cache.pop_front().unwrap().pixel_bytes;
    }
}

/// Resolve a 720px Auto input against the current original and RAW decode options.
/// Existing libraries, changed sources and incompatible thumbnail decodes use the usual loader.
pub fn auto_source(path: &Path, settings: &Settings) -> Result<Photo> {
    let original = Key::new(path, settings).and_then(|key| content_hash(path).map(|hash| (key, hash)));
    if let Some(photo) = original.as_ref().and_then(|(key, hash)| cached(key, *hash)) {
        let _hit = grainy_core::timing::Span::new("library.auto.cached");
        return Ok((*photo).clone());
    }
    let _miss = grainy_core::timing::Span::new("library.auto.decoded");
    let photo = load_photo(path, Some(AUTO_SIZE), settings)?.photo;
    if let Some((key, hash)) = original.filter(|(_, hash)| {
        !matches!(&photo, Photo::Camera(c) if c.raw_info().gain_table_map.is_some())
            && content_hash(path) == Some(*hash)
    }) {
        remember(key, hash, Arc::new(photo.clone()));
    }
    Ok(photo)
}

fn cached(key: &Key, hash: [u8; 32]) -> Option<Arc<Photo>> {
    SOURCES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|entry| &entry.key == key && entry.hash == hash)
        .map(|entry| Arc::clone(&entry.photo))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_timestamps_and_lengths_cannot_hide_an_original_change() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("camera.dng");
        std::fs::write(&path, b"first").unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        let mut settings = grainy_core::normalized(&Default::default());
        settings.set("working_space", serde_json::json!("sRGB"));
        let key = Key::new(&path, &settings).unwrap();
        SOURCES.lock().unwrap().push_back(Entry {
            key,
            hash: content_hash(&path).unwrap(),
            pixel_bytes: 12,
            photo: Arc::new(Photo::Linear(grainy_core::Image::zeros((1, 1, 3)))),
        });
        assert!(cached(&Key::new(&path, &settings).unwrap(), content_hash(&path).unwrap()).is_some());
        settings.set("working_space", serde_json::json!("ProPhoto"));
        assert!(cached(&Key::new(&path, &settings).unwrap(), content_hash(&path).unwrap()).is_none());
        settings.set("working_space", serde_json::json!("sRGB"));
        std::fs::write(&path, b"later").unwrap();
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        assert!(cached(&Key::new(&path, &settings).unwrap(), content_hash(&path).unwrap()).is_none());
        let key = Key::new(&path, &settings).unwrap();
        SOURCES.lock().unwrap().retain(|entry| entry.key != key);
    }
}
