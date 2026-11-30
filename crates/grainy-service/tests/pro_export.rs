use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use grainy_core::export::CollisionPolicy;
use grainy_platform::export_safety::{
    write_export_bytes, write_original_and_sidecar, ExportWriteError, OverwriteGuard,
};
use grainy_service::export::{
    check_export_naming, export_batches, export_folder, export_plans_with_options, export_records, file_stem_ext,
    name_values_ext, preview_filename, safe_filename, ExportJob, ExportOptions, Exporter, PlanAction, PlanRefusal,
};
use grainy_service::Failure;
use serde_json::{json, Value};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("grainy-service-pro-export-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn tempdir() -> Result<TempDir, std::io::Error> {
    Ok(TempDir::new())
}

struct DummyExporter {
    payload_tag: &'static str,
}

impl Default for DummyExporter {
    fn default() -> Self {
        Self { payload_tag: "exported" }
    }
}

fn map_write_err(err: ExportWriteError) -> Failure {
    match err {
        ExportWriteError::Refused(r) => Failure::new("OverwriteRefused", r.english_message()),
        ExportWriteError::Cancelled => Failure::new("Cancelled", "cancelled"),
        ExportWriteError::Io(e) => Failure::io(&e),
    }
}

impl Exporter for DummyExporter {
    fn export_image(&self, job: &ExportJob<'_>) -> Result<Value, Failure> {
        let src = job.record["path"].as_str().map(Path::new);
        let bytes = format!("{}:{}", self.payload_tag, job.record["name"].as_str().unwrap_or(""));
        write_export_bytes(job.destination, src, bytes.as_bytes(), &job.guard, job.cancel).map_err(map_write_err)?;
        Ok(json!([100, 80]))
    }

    fn copy_original(&self, record: &Value, destination: &Path) -> Result<Value, Failure> {
        self.copy_original_with_guard(record, destination, &OverwriteGuard::default(), None)
    }

    fn copy_original_with_guard(
        &self,
        record: &Value,
        destination: &Path,
        guard: &OverwriteGuard,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, Failure> {
        let src = Path::new(record["path"].as_str().unwrap_or(""));
        let side = grainy_platform::export_safety::with_xmp_extension(destination);
        let xmp = format!("<xmp>{}:{}</xmp>", self.payload_tag, record["name"].as_str().unwrap_or(""));
        write_original_and_sidecar(src, destination, &side, xmp.as_bytes(), guard, cancel).map_err(map_write_err)?;
        Ok(json!([100, 80]))
    }
}

fn sample_record(id: i64, path: &Path, date: &str, camera: &str) -> Value {
    json!({
        "id": id,
        "name": path.file_name().unwrap().to_string_lossy(),
        "path": path.to_string_lossy(),
        "settings": {},
        "info": {"date": date, "camera": camera, "width": 100, "height": 80},
        "user_metadata": {},
        "keywords": ""
    })
}

#[test]
fn extended_naming_tokens_and_live_preview_work() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("DSC01234.RAF");
    let rec = sample_record(1, &src, "2026:07:19 14:22:00", "FUJIFILM X-T5");

    let tpl = "{yyyymmdd}_{custom}_{stem}_{n:03d}_{export_preset}";
    check_export_naming(&json!(tpl)).unwrap();
    let values = name_values_ext(&rec, "Seoul Trip", "Web JPEG");
    assert_eq!(values["year"], "2026");
    assert_eq!(values["month"], "07");
    assert_eq!(values["day"], "19");
    assert_eq!(values["yyyymmdd"], "20260719");
    assert_eq!(values["custom"], "Seoul Trip");
    assert_eq!(values["export_preset"], "Web JPEG");

    let preview = preview_filename(tpl, "DSC01234", 10, &values, "JPEG", &src.to_string_lossy()).unwrap();
    assert_eq!(preview, "20260719_Seoul Trip_DSC01234_010_Web JPEG.jpg");

    // Empty optional tokens drop one adjacent separator cleanly.
    let empty_vals = name_values_ext(&rec, "", "");
    let stem = file_stem_ext("{year}-{month}-{day}_{custom}_{stem}_{n:02d}", "DSC01234", 5, &empty_vals).unwrap();
    assert_eq!(stem, "2026-07-19_DSC01234_05");
}

#[test]
fn collision_policies_handle_rename_skip_and_protect_originals() {
    let dir = tempdir().unwrap();
    let originals_dir = dir.path().join("originals");
    let export_dir = dir.path().join("exports");
    std::fs::create_dir_all(&originals_dir).unwrap();
    std::fs::create_dir_all(&export_dir).unwrap();

    let orig_a = originals_dir.join("IMG_001.jpg");
    let orig_b = originals_dir.join("IMG_002.jpg");
    let catalog_other = export_dir.join("OTHER_ORIG.jpg");
    std::fs::write(&orig_a, b"ORIGINAL_A_BYTES").unwrap();
    std::fs::write(&orig_b, b"ORIGINAL_B_BYTES").unwrap();
    std::fs::write(&catalog_other, b"CATALOG_OTHER_BYTES").unwrap();

    // Seed an unproven third-party file in export_dir (not created by Grainy, no receipt).
    let unproven = export_dir.join("IMG_001_010.jpg");
    std::fs::write(&unproven, b"FOREIGN_FILE").unwrap();

    let recs = vec![
        sample_record(1, &orig_a, "2026:05:01 10:00:00", "Sony"),
        sample_record(2, &orig_b, "2026:05:01 10:05:00", "Sony"),
    ];

    // 1. Default Rename policy with sequence_start=10: IMG_001_010.jpg -> IMG_001_010_2.jpg, IMG_002_011.jpg.
    let rename_opts = ExportOptions {
        naming: "{stem}_{n:03d}".into(),
        sequence_start: 10,
        collision: CollisionPolicy::Rename,
        ..ExportOptions::default()
    };
    let plans = export_plans_with_options(&recs, &export_dir, &rename_opts).unwrap();
    assert_eq!(plans[0].action, PlanAction::Write);
    assert!(plans[0].destination.ends_with("IMG_001_010_2.jpg"), "got {}", plans[0].destination);
    assert!(plans[1].destination.ends_with("IMG_002_011.jpg"), "got {}", plans[1].destination);

    // 2. Skip policy: IMG_001_010.jpg is skipped (untouched), IMG_002_011.jpg is written (and gets a receipt!).
    let skip_opts = ExportOptions { collision: CollisionPolicy::Skip, ..rename_opts.clone() };
    let res = export_records(&recs, &export_dir, &skip_opts, None, None, &DummyExporter::default(), true, 1).unwrap();
    assert_eq!(res["skipped"], 1);
    assert_eq!(res["outputs"].as_array().unwrap().len(), 1);
    assert_eq!(res["failures"].as_array().unwrap().len(), 0);
    assert_eq!(std::fs::read(&unproven).unwrap(), b"FOREIGN_FILE");

    assert_eq!(std::fs::read(&catalog_other).unwrap(), b"CATALOG_OTHER_BYTES");
}

#[test]
fn multi_preset_same_filename_never_overwrites_earlier_preset_in_same_run() {
    let dir = tempdir().unwrap();
    let recs = [sample_record(1, &dir.path().join("photo.png"), "", "")];
    for collision in [CollisionPolicy::Rename, CollisionPolicy::Skip] {
        let folder = dir.path().join(collision.as_str());
        std::fs::create_dir(&folder).unwrap();
        let opts = ExportOptions { naming: "same".into(), collision, ..ExportOptions::default() };
        let batches = [(folder.clone(), opts.clone()), (folder.clone(), opts)];
        let res = export_batches(&recs, &batches, None, None, &DummyExporter::default(), true, 1).unwrap();
        assert_eq!(res["outputs"].as_array().unwrap().len(), if collision == CollisionPolicy::Rename { 2 } else { 1 });
        assert!(res["failures"].as_array().unwrap().is_empty());
        assert!(folder.join("same.jpg").exists());
        assert_eq!(folder.join("same_2.jpg").exists(), collision == CollisionPolicy::Rename);
    }
}

#[test]
fn naming_tokens_and_subfolder_cannot_escape_export_folder() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("DSC0001.RAF");
    std::fs::write(&src, b"RAW").unwrap();
    let rec = sample_record(1, &src, "2026:07:19 14:22:00", "FUJI");

    // Hostile custom_text / export_preset values with `..`, separators, drive letters, and reserved names
    // must be sanitized into safe single filenames inside the export folder.
    for hostile in ["../escape", r"..\..\windows\system32", "C:\\evil", "CON", "COM¹", "LPT²", "a\x7fb"] {
        let vals = name_values_ext(&rec, hostile, hostile);
        let stem = file_stem_ext("{custom}_{export_preset}", "DSC0001", 1, &vals).unwrap();
        let name = safe_filename(&stem, ".jpg", 1);
        assert!(
            !name.contains('/') && !name.contains('\\') && !name.contains(':') && !name.contains('\x7f'),
            "got {name}"
        );
        assert!(name != "." && name != "..");
    }

    // Subfolder rejects traversal, separators, control chars, and superscript Windows devices.
    for bad_sub in ["..", ".", "a/b", r"a\b", "C:", "CON", "sub\x1f", "trailing.", "trailing "] {
        assert!(
            export_folder(dir.path(), Some(&json!(bad_sub)), &[], false).is_err(),
            "subfolder {bad_sub:?} must be rejected"
        );
    }

    // Core validators also reject traversal, reserved names, and control chars in custom_text and subfolder.
    for bad in ["..", ".", "CON", "COM¹", "a/b", r"a\b", "x\x1fy"] {
        assert!(grainy_core::export::validate_custom_text(bad).is_err(), "custom_text {bad:?} must be rejected");
        assert_eq!(
            grainy_core::export::validate_subfolder(bad).is_err(),
            bad != "COM¹" || cfg!(windows),
            "subfolder {bad:?} must be rejected"
        );
    }
}

#[test]
fn cancel_flag_leaves_existing_verified_export_intact_and_counts_as_skipped() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("IMG_001.jpg");
    std::fs::write(&src, b"ORIG").unwrap();
    let export_dir = dir.path().join("exports");
    std::fs::create_dir_all(&export_dir).unwrap();
    let rec = vec![sample_record(1, &src, "2026:05:01 10:00:00", "Sony")];

    let opts =
        ExportOptions { naming: "{stem}".into(), collision: CollisionPolicy::Rename, ..ExportOptions::default() };
    let first =
        export_records(&rec, &export_dir, &opts, None, None, &DummyExporter { payload_tag: "v1" }, true, 1).unwrap();
    assert_eq!(first["outputs"].as_array().unwrap().len(), 1);
    let out_file = export_dir.join("IMG_001.jpg");
    assert_eq!(std::fs::read(&out_file).unwrap(), b"v1:IMG_001.jpg");

    // Pre-cancelled run must leave v1 intact, report skipped=1, failures=0.
    let cancel = AtomicBool::new(true);
    let second =
        export_records(&rec, &export_dir, &opts, Some(&cancel), None, &DummyExporter { payload_tag: "v2" }, true, 1)
            .unwrap();
    assert_eq!(second["outputs"].as_array().unwrap().len(), 0);
    assert_eq!(second["failures"].as_array().unwrap().len(), 0);
    assert_eq!(second["skipped"], 1);
    assert_eq!(std::fs::read(&out_file).unwrap(), b"v1:IMG_001.jpg");

    // Verify PlanRefusal Korean + English messages are non-empty and distinct.
    assert_ne!(PlanRefusal::PathEscape.english_message(), PlanRefusal::PathEscape.korean_message());
}

#[cfg(any(windows, unix))]
#[test]
fn linked_export_folders_keep_desktop_and_mcp_destination_rules() {
    use grainy_platform::export_safety::resolve_safe_subfolder;
    let dir = tempdir().unwrap();
    let root = dir.path().join("exports");
    let sibling = root.join("actual");
    let outside = dir.path().join("another-drive");
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::create_dir(&outside).unwrap();
    for (name, target) in [("sibling", &sibling), ("external", &outside)] {
        let link = root.join(name);
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, &link).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success());
        let chosen = resolve_safe_subfolder(&root, name).unwrap();
        assert_eq!(chosen.canonicalize().unwrap(), target.canonicalize().unwrap());
        let mcp = export_folder(&root, Some(&json!(name)), &[], false);
        assert_eq!(mcp.is_ok(), name == "sibling");
        assert!(export_folder(&link, None, &[], false).is_ok());
    }
}

#[test]
fn legacy_device_templates_keep_their_portable_output_spelling() {
    for legacy in ["part\x7fA", "part\u{0080}A", " leading"] {
        check_export_naming(&json!(legacy)).unwrap();
        assert!(grainy_core::export::validate_subfolder(legacy).is_ok());
        assert!(export_folder(tempdir().unwrap().path(), Some(&json!(legacy)), &[], false).is_ok());
    }
    for name in ["COM¹", "LPT²"] {
        assert_eq!(export_folder(tempdir().unwrap().path(), Some(&json!(name)), &[], false).is_err(), cfg!(windows));
    }
    assert!(grainy_core::export::validate_custom_text("x\x7fy").is_err());
    for name in ["COM¹", "LPt²", "COM³.copy"] {
        check_export_naming(&json!(name)).unwrap();
        assert_eq!(safe_filename(name, ".jpg", 1), format!("_{name}.jpg"));
    }
    assert!(check_export_naming(&json!("CON")).is_err());
}
