use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use grainy_core::export::CollisionPolicy;
use grainy_service::export::{
    check_export_naming, export_plans_with_options, export_records, file_stem_ext, name_values_ext, original_path_key,
    preview_filename, ExportJob, ExportOptions, Exporter, PlanAction,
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

struct DummyExporter;

impl Exporter for DummyExporter {
    fn export_image(&self, job: &ExportJob<'_>) -> Result<Value, Failure> {
        if !job.overwrite && job.destination.exists() {
            return Err(Failure::new("FileExistsError", "exists"));
        }
        std::fs::write(job.destination, format!("exported:{}", job.record["name"].as_str().unwrap_or("")))
            .map_err(|e| Failure::io(&e))?;
        Ok(json!([100, 80]))
    }

    fn copy_original(&self, record: &Value, destination: &Path) -> Result<Value, Failure> {
        if destination.exists() {
            return Err(Failure::new("FileExistsError", "exists"));
        }
        std::fs::write(destination, format!("origcopy:{}", record["name"].as_str().unwrap_or("")))
            .map_err(|e| Failure::io(&e))?;
        Ok(json!([100, 80]))
    }

    fn copy_original_with_overwrite(
        &self,
        record: &Value,
        destination: &Path,
        overwrite: bool,
    ) -> Result<Value, Failure> {
        if !overwrite && destination.exists() {
            return Err(Failure::new("FileExistsError", "exists"));
        }
        std::fs::write(destination, format!("origcopy-ow:{}", record["name"].as_str().unwrap_or("")))
            .map_err(|e| Failure::io(&e))?;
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
fn collision_policies_handle_rename_skip_overwrite_and_protect_originals() {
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

    // Seed an earlier export in export_dir.
    let earlier = export_dir.join("IMG_001_010.jpg");
    std::fs::write(&earlier, b"OLD_EXPORT").unwrap();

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

    // 2. Skip policy: IMG_001_010.jpg is skipped (untouched), IMG_002_011.jpg is written.
    let skip_opts = ExportOptions { collision: CollisionPolicy::Skip, ..rename_opts.clone() };
    let res = export_records(&recs, &export_dir, &skip_opts, None, None, &DummyExporter, true, 1).unwrap();
    assert_eq!(res["skipped"], 1);
    assert_eq!(res["outputs"].as_array().unwrap().len(), 1);
    assert_eq!(res["failures"].as_array().unwrap().len(), 0);
    assert_eq!(std::fs::read(&earlier).unwrap(), b"OLD_EXPORT");

    // 3. Overwrite policy: replaces earlier export IMG_001_010.jpg cleanly.
    let overwrite_opts = ExportOptions { collision: CollisionPolicy::Overwrite, ..rename_opts };
    let res = export_records(&recs, &export_dir, &overwrite_opts, None, None, &DummyExporter, true, 1).unwrap();
    assert_eq!(res["outputs"].as_array().unwrap().len(), 2);
    assert_eq!(res["failures"].as_array().unwrap().len(), 0);
    assert_eq!(std::fs::read(&earlier).unwrap(), b"exported:IMG_001.jpg");

    // 4. Overwrite into originals_dir with naming `{stem}` MUST refuse overwriting orig_a & orig_b!
    let mut protected = HashSet::new();
    protected.insert(original_path_key(&catalog_other));
    let danger_opts = ExportOptions {
        naming: "{stem}".into(),
        collision: CollisionPolicy::Overwrite,
        protected_originals: protected.clone(),
        ..ExportOptions::default()
    };
    let res = export_records(&recs, &originals_dir, &danger_opts, None, None, &DummyExporter, true, 1).unwrap();
    assert_eq!(res["outputs"].as_array().unwrap().len(), 0);
    assert_eq!(res["failures"].as_array().unwrap().len(), 2);
    assert!(res["failures"][0].as_str().unwrap().contains("cannot overwrite an original photo"));
    assert_eq!(std::fs::read(&orig_a).unwrap(), b"ORIGINAL_A_BYTES");
    assert_eq!(std::fs::read(&orig_b).unwrap(), b"ORIGINAL_B_BYTES");

    // 5. Overwrite targeting another catalog original (not in batch!) MUST also be refused!
    let catalog_hit_opts = ExportOptions {
        naming: "OTHER_ORIG".into(),
        collision: CollisionPolicy::Overwrite,
        protected_originals: protected,
        ..ExportOptions::default()
    };
    let res = export_records(&recs[..1], &export_dir, &catalog_hit_opts, None, None, &DummyExporter, true, 1).unwrap();
    assert_eq!(res["outputs"].as_array().unwrap().len(), 0);
    assert_eq!(res["failures"].as_array().unwrap().len(), 1);
    assert!(res["failures"][0].as_str().unwrap().contains("cannot overwrite an original photo"));
    assert_eq!(std::fs::read(&catalog_other).unwrap(), b"CATALOG_OTHER_BYTES");

    // 6. Two photos in the same batch resolving to the same filename under Overwrite: second is refused!
    let same_name_opts = ExportOptions {
        naming: "static_name".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    let res = export_records(&recs, &export_dir, &same_name_opts, None, None, &DummyExporter, true, 1).unwrap();
    assert_eq!(res["outputs"].as_array().unwrap().len(), 1);
    assert_eq!(res["failures"].as_array().unwrap().len(), 1);
    assert!(res["failures"][0].as_str().unwrap().contains("same filename"));
}
