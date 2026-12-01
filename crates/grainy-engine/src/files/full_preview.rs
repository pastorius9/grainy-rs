//! Share the original RAW decode already owned by the preview worker with an export.
use super::{extension, fingerprint, load_photo, Metadata, Photo, Result, RAW_EXTENSIONS};
use grainy_core::Settings;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    stamp: Value,
    digest: [u8; 32],
    space: String,
    camera: bool,
    photo: Weak<Photo>,
}

// Dropping the preview releases the frame even if the last filename stays here.
static LAST: Mutex<Option<Entry>> = Mutex::new(None);

fn content_digest(path: &Path, cancelled: impl Fn() -> bool) -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    // Hash sequentially in large blocks. First use validates the entire original on the
    // foreground worker, including replacements that preserve the file's stamp.
    let mut reader = BufReader::with_capacity(256 * 1024, File::open(path).ok()?);
    while !cancelled() {
        let block = match reader.fill_buf() {
            Ok(block) => block,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        if block.is_empty() {
            return Some(hash.finalize().into());
        }
        hash.update(block);
        let count = block.len();
        reader.consume(count);
    }
    None
}

/// Load an online, uncropped, original-resolution preview. The export path may borrow
/// its immutable pixels while the caller keeps them. Reduced and offline previews use
/// their existing loaders.
pub fn load_full_preview(path: &Path, settings: &Settings) -> Result<(Arc<Photo>, Metadata)> {
    Ok(PreparedFull::load(path, settings)?.publish())
}

/// An original whose on-disk content matched, held back from export until displayed.
#[derive(Clone)]
pub struct VerifiedFull(PreparedFull);

impl VerifiedFull {
    /// Publish this verified original for export reuse and return its pixels and metadata.
    pub fn publish(self) -> (Arc<Photo>, Metadata) {
        self.0.publish()
    }
}

/// An original decoded for a possible zoom. Only a displayed source becomes available to export.
#[derive(Clone)]
pub struct PreparedFull {
    photo: Arc<Photo>,
    metadata: Metadata,
    entry: Option<Entry>,
}

impl PreparedFull {
    /// Borrow the immutable pixels for speculative development. Foreground use still
    /// validates and publishes the original through `take_matching`.
    pub fn pixels_for_preview(&self) -> &Arc<Photo> {
        &self.photo
    }

    /// The decoded RGB frame and its calibration must fit the worker's read-ahead policy.
    pub fn fits_read_ahead(&self, pixel_budget: usize) -> bool {
        !self.photo.has_spatial_gain_map() && self.photo.pixels().len() <= pixel_budget / size_of::<f32>()
    }

    /// Use the foreground loader and record the file identity alongside the immutable pixels.
    pub fn load(path: &Path, settings: &Settings) -> Result<Self> {
        let is_raw = RAW_EXTENSIONS.contains(&extension(path).as_str());
        let (digest, loaded) = rayon::join(
            || is_raw.then(|| content_digest(path, || false)).flatten(),
            || load_photo(path, None, settings),
        );
        let loaded = loaded?;
        let photo = Arc::new(loaded.photo);
        let entry = digest.zip(loaded.metadata.get("file_fingerprint")).map(|(digest, stamp)| Entry {
            path: path.to_owned(),
            stamp: stamp.clone(),
            digest,
            space: settings.str("working_space").to_owned(),
            camera: grainy_raw::rawcolor::enabled(settings),
            photo: Arc::downgrade(&photo),
        });
        Ok(Self { photo, metadata: loaded.metadata, entry })
    }

    fn publish(self) -> (Arc<Photo>, Metadata) {
        if let Some(entry) = self.entry {
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(entry);
        }
        (self.photo, self.metadata)
    }

    /// Promote read-ahead only if the current original still matches, including its content.
    pub fn take_matching(&self, path: &Path, settings: &Settings) -> Option<(Arc<Photo>, Metadata)> {
        self.take_matching_while(path, settings, || false)
    }

    /// Verify content match without publishing for export until the foreground accepts it.
    pub fn verify_while(&self, path: &Path, settings: &Settings, cancelled: impl Fn() -> bool) -> Option<VerifiedFull> {
        let entry = self.entry.as_ref()?;
        (entry.matches(path, settings)
            && !cancelled()
            && unchanged(path, &entry.stamp, entry.digest, &cancelled)?
            && !cancelled())
        .then(|| VerifiedFull(self.clone()))
    }

    /// Abandon verification between blocks when the foreground selects another preview.
    pub fn take_matching_while(
        &self,
        path: &Path,
        settings: &Settings,
        cancelled: impl Fn() -> bool,
    ) -> Option<(Arc<Photo>, Metadata)> {
        self.verify_while(path, settings, cancelled).map(VerifiedFull::publish)
    }
}

impl Entry {
    fn matches(&self, path: &Path, settings: &Settings) -> bool {
        self.path == path
            && self.space == settings.str("working_space")
            && self.camera == grainy_raw::rawcolor::enabled(settings)
    }
}

pub(super) fn for_export(path: &Path, settings: &Settings) -> Option<Arc<Photo>> {
    let (photo, stamp, expected_digest) = {
        let guard = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.as_ref()?;
        if !entry.matches(path, settings) {
            return None;
        }
        (entry.photo.upgrade()?, entry.stamp.clone(), entry.digest)
    };
    unchanged(path, &stamp, expected_digest, || false)?.then_some(photo)
}

fn unchanged(path: &Path, stamp: &Value, digest: [u8; 32], cancelled: impl Fn() -> bool) -> Option<bool> {
    let current = {
        let _span = grainy_core::timing::Span::new("preview.validate_stamp");
        let info = std::fs::metadata(path).ok()?;
        fingerprint(path, info.len(), info.modified().ok()?).ok()?
    };
    if current != *stamp {
        return Some(false);
    }
    let _span = grainy_core::timing::Span::new("preview.validate_content");
    Some(content_digest(path, cancelled)? == digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{export_photo, ExportRequest};
    use serde_json::json;

    #[test]
    fn validation_can_stop_before_the_next_block() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blocks");
        let bytes = vec![0x27; 3 * 256 * 1024];
        std::fs::write(&path, &bytes).unwrap();
        let checks = std::cell::Cell::new(0);
        assert!(content_digest(&path, || {
            checks.set(checks.get() + 1);
            checks.get() == 2
        })
        .is_none());
        assert_eq!(checks.get(), 2);
        let expected: [u8; 32] = Sha256::digest(bytes).into();
        assert_eq!(content_digest(&path, || false), Some(expected));
    }

    #[test]
    fn cancelled_validation_never_returns_or_publishes_an_unverified_source() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cancelled.dng");
        std::fs::copy(grainy_testkit::root().join("golden/rawload/_files/bayer0.dng"), &path).unwrap();
        let settings = grainy_core::defaults();
        let pending = PreparedFull::load(&path, &settings).unwrap();
        // Cancel after the first check: neither the unmodified file nor a modified copy may be used.
        let calls = std::cell::Cell::new(0);
        assert!(pending
            .take_matching_while(&path, &settings, || {
                calls.set(calls.get() + 1);
                calls.get() >= 2
            })
            .is_none());
        assert!(for_export(&path, &settings).is_none());
        let mtime = path.metadata().unwrap().modified().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
        assert!(pending.take_matching_while(&path, &settings, || true).is_none());
        assert!(for_export(&path, &settings).is_none());
    }

    #[test]
    fn verify_while_does_not_publish_until_accepted() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("staged.dng");
        std::fs::copy(grainy_testkit::root().join("golden/rawload/_files/bayer0.dng"), &path).unwrap();
        let settings = grainy_core::defaults();
        let pending = PreparedFull::load(&path, &settings).unwrap();
        let verified = pending.verify_while(&path, &settings, || false).expect("unchanged file verifies");
        assert!(for_export(&path, &settings).is_none(), "verification alone must not publish to export");
        let (photo, _meta) = verified.publish();
        assert!(Arc::ptr_eq(&photo, &for_export(&path, &settings).unwrap()));
    }

    #[test]
    fn speculative_zoom_rejects_a_replaced_raw_with_the_same_timestamp() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("zoom.dng");
        std::fs::copy(grainy_testkit::root().join("golden/rawload/_files/bayer0.dng"), &path).unwrap();
        let settings = grainy_core::defaults();
        let pending = PreparedFull::load(&path, &settings).unwrap();
        let bytes = pending.photo.pixels().len() * size_of::<f32>();
        assert!(pending.fits_read_ahead(bytes));
        assert!(!pending.fits_read_ahead(bytes - 1));
        assert!(for_export(&path, &settings).is_none());
        let mtime = path.metadata().unwrap().modified().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
        assert!(pending.take_matching(&path, &settings).is_none());
    }

    #[test]
    fn export_reuses_only_live_matching_original_and_renders_current_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("source.dng");
        std::fs::copy(grainy_testkit::root().join("golden/rawload/_files/bayer0.dng"), &path).unwrap();
        let settings = Settings(grainy_core::normalized(&Default::default()).0);
        let mut edited = settings.clone();
        edited.0.insert("exposure".into(), json!(0.68));
        let request = ExportRequest { format: grainy_codecs::ExportFormat::Png, ..Default::default() };
        let output = |name: &str| {
            let dest = tmp.path().join(name);
            export_photo(&path, &dest, &edited.0, &request).unwrap();
            grainy_codecs::load_image(&dest, &Default::default(), &super::super::Cms::for_loading()).unwrap().pixels
        };
        let cold = output("cold.png");
        let (pixels, _) = load_full_preview(&path, &settings).unwrap();
        assert!(Arc::ptr_eq(&pixels, &for_export(&path, &edited).unwrap()));
        assert_eq!(cold, output("warm.png"));
        let mut other = edited.clone();
        other.0.insert("working_space".into(), json!("ProPhoto"));
        assert!(for_export(&path, &other).is_none());
        other = edited.clone();
        other.0.insert("raw_mode".into(), json!("legacy"));
        other.0.insert("dcp_profile".into(), json!(false));
        other.0.insert("negative".into(), json!(!grainy_raw::rawcolor::enabled(&edited)));
        assert!(for_export(&path, &other).is_none());
        drop(pixels);
        assert!(for_export(&path, &edited).is_none());
        let (_keep, _) = load_full_preview(&path, &settings).unwrap();
        let mtime = path.metadata().unwrap().modified().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
        assert!(for_export(&path, &edited).is_none());
    }
}
