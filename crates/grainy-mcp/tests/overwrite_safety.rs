//! Reproduction and regression tests for MCP export_photos overwrite safety.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use grainy_catalog::Catalog;
use grainy_mcp::headless::{Headless, Mode};
use grainy_mcp::service::{Config, McpService};
use grainy_mcp::{GrainyTools, Gui, Tools};
use serde_json::{json, Value};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("grainy-mcp-overwrite-safety-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let canon = std::fs::canonicalize(&dir).unwrap();
        let clean = canon.to_string_lossy();
        Self(PathBuf::from(clean.strip_prefix(r"\\?\").unwrap_or(&clean)))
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

fn fixture_png() -> PathBuf {
    grainy_testkit::root().join("golden").join("mcp").join("_files").join("garden.png")
}

fn setup_mcp(root: &Path) -> (Arc<McpService>, Arc<Headless>, GrainyTools, PathBuf) {
    let lib = root.join("library");
    let photos = root.join("photos");
    let settings = root.join("settings");
    let pictures = root.join("Pictures").join("Grainy");
    for d in [&lib, &photos, &settings, &pictures] {
        std::fs::create_dir_all(d).unwrap();
    }

    let photo_path = photos.join("DSC_1234.png");
    std::fs::copy(fixture_png(), &photo_path).unwrap();

    let catalog = Catalog::new(&lib).unwrap();
    let info = json!({"width": 240, "height": 160, "date": "2026:08:15 09:30:00", "camera": "TestCam"});
    catalog.add(&photo_path.to_string_lossy(), None, Some(&info), false).unwrap();

    let config = Config { directory: lib, settings_folder: settings, program_folders: Vec::new(), pictures };
    let service = McpService::new(config);
    let host = Headless::new(catalog, Mode::Threaded);
    let gui: Arc<dyn Gui> = host.clone();
    let tools = GrainyTools::new(service.clone(), Some(gui));
    (service, host, tools, photo_path)
}

fn call_tool(tools: &GrainyTools, name: &str, args: Value) -> (bool, Value) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let reply = tools.call(name, &args, false, deadline).expect("tool call should not fault");
    let is_error = reply.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let text = reply["content"][0]["text"].as_str().unwrap_or("");
    let parsed = serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()));
    (is_error, parsed)
}

fn wait_if_job(tools: &GrainyTools, value: Value) -> Value {
    if let Some(job) = value.get("job").and_then(Value::as_str) {
        let (err, res) = call_tool(tools, "get_job", json!({"job": job, "wait": 20}));
        assert!(!err, "get_job failed: {res}");
        res
    } else {
        value
    }
}

#[test]
fn repro_mcp_overwrite_must_not_replace_camera_jpeg_unrelated_or_edited_export() {
    let dir = TempDir::new();
    let (_service, _host, tools, photo_path) = setup_mcp(dir.path());

    // 1. Camera JPEG beside imported photo (not in catalog).
    let camera_jpg = photo_path.parent().unwrap().join("DSC_1234.JPG");
    let camera_bytes = b"CAMERA_SOOC_JPEG".to_vec();
    std::fs::write(&camera_jpg, &camera_bytes).unwrap();

    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": photo_path.parent().unwrap().to_string_lossy(),
            "format": "JPEG",
            "naming": "{stem}",
            "on_collision": "overwrite"
        }),
    );
    assert!(!err, "call_tool failed: {res}");
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 0, "must not overwrite camera JPEG: {done}");
    assert_eq!(done["failed"], 1, "must report failure: {done}");
    assert_eq!(std::fs::read(&camera_jpg).unwrap(), camera_bytes, "camera JPEG must stay untouched");

    // 2. Unrelated file in export folder.
    let out_dir = dir.path().join("exports");
    std::fs::create_dir_all(&out_dir).unwrap();
    let unrelated = out_dir.join("DSC_1234_grainy.jpg");
    let unrelated_bytes = b"UNRELATED_FILE".to_vec();
    std::fs::write(&unrelated, &unrelated_bytes).unwrap();

    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": out_dir.to_string_lossy(),
            "format": "JPEG",
            "on_collision": "overwrite"
        }),
    );
    assert!(!err, "call_tool failed: {res}");
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 0, "must not overwrite unrelated file: {done}");
    assert_eq!(done["failed"], 1, "must report failure: {done}");
    assert_eq!(std::fs::read(&unrelated).unwrap(), unrelated_bytes, "unrelated file must stay untouched");

    // 3. Earlier MCP export later edited externally.
    let edited_dir = dir.path().join("edited");
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": edited_dir.to_string_lossy(),
            "format": "JPEG"
        }),
    );
    assert!(!err);
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 1);
    let exported = edited_dir.join("DSC_1234_grainy.jpg");
    let edited_bytes = b"EDITED_IN_PHOTOSHOP".to_vec();
    std::fs::write(&exported, &edited_bytes).unwrap();

    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": edited_dir.to_string_lossy(),
            "format": "JPEG",
            "on_collision": "overwrite"
        }),
    );
    assert!(!err);
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 0, "must not overwrite externally edited export: {done}");
    assert_eq!(done["failed"], 1, "must report failure: {done}");
    assert_eq!(std::fs::read(&exported).unwrap(), edited_bytes, "edited export must stay untouched");
}

#[test]
fn mcp_verified_overwrite_original_pair_multi_preset_watermark_and_description_are_safe() {
    let dir = TempDir::new();
    let (_service, _host, tools, _photo_path) = setup_mcp(dir.path());

    // 1. Tool description truthfully documents on_collision rules (never claims "never overwrite").
    let defs = grainy_mcp::tools::definitions();
    let exp_def = defs.iter().find(|d| d["name"] == "export_photos").expect("export_photos tool");
    let desc = exp_def["description"].as_str().unwrap();
    assert!(!desc.contains("never overwrite"), "description must not contradict on_collision=overwrite: {desc}");
    assert!(desc.contains("unchanged earlier Grainy exports") && desc.contains("never originals"), "desc: {desc}");

    // 2. Original + Settings: foreign .xmp sidecar is refused without writing either file;
    //    both-proven pair CAN be replaced cleanly.
    let orig_dir = dir.path().join("orig_pair");
    std::fs::create_dir_all(&orig_dir).unwrap();
    let foreign_xmp = orig_dir.join("DSC_1234.xmp");
    std::fs::write(&foreign_xmp, b"<xmp>foreign</xmp>").unwrap();
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": orig_dir.to_string_lossy(),
            "preset": "Original + Settings",
            "naming": "{stem}",
            "on_collision": "overwrite"
        }),
    );
    assert!(!err, "call_tool failed: {res}");
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 0);
    assert_eq!(done["failed"], 1);
    assert_eq!(std::fs::read(&foreign_xmp).unwrap(), b"<xmp>foreign</xmp>");
    assert!(!orig_dir.join("DSC_1234.png").exists());

    let clean_orig = dir.path().join("orig_verified");
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": clean_orig.to_string_lossy(),
            "preset": "Original + Settings",
            "naming": "{stem}"
        }),
    );
    assert!(!err, "call_tool failed: {res}");
    assert_eq!(wait_if_job(&tools, res)["exported"], 1);
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": clean_orig.to_string_lossy(),
            "preset": "Original + Settings",
            "naming": "{stem}",
            "on_collision": "overwrite"
        }),
    );
    assert!(!err, "call_tool failed: {res}");
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 1, "verified Original+Settings pair must replace cleanly: {done}");
    assert_eq!(done["failed"], 0);

    // 3. Multi-preset collision under Overwrite: dry_run and actual export both refuse Preset 2
    //    instead of letting Preset 2 overwrite Preset 1's output!
    let multi_dir = dir.path().join("multi_collide");
    let (err, dry) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": multi_dir.to_string_lossy(),
            "presets": ["Web JPEG (2048px)", "Full-Size JPEG"],
            "naming": "{stem}",
            "on_collision": "overwrite",
            "dry_run": true
        }),
    );
    assert!(!err, "dry_run failed: {dry}");
    assert_eq!(dry["planned"], 1, "second preset with same filename must be refused in dry_run: {dry}");
    assert_eq!(dry["errors"].as_array().unwrap().len(), 1, "dry_run must report refusal: {dry}");
    assert!(dry["errors"][0]["error"].as_str().unwrap_or("").contains("multiple presets"), "dry_run error: {dry}");

    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": multi_dir.to_string_lossy(),
            "presets": ["Web JPEG (2048px)", "Full-Size JPEG"],
            "naming": "{stem}",
            "on_collision": "overwrite"
        }),
    );
    assert!(!err);
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 1, "only first preset may write: {done}");
    assert_eq!(done["failed"], 1, "second colliding preset must fail: {done}");

    // 4. Watermark image_path pointing inside Grainy's own settings/library folder MUST be refused!
    let secret = dir.path().join("settings").join("secret.png");
    std::fs::write(&secret, b"\x89PNG\r\n\x1a\n").unwrap();
    let (err, msg) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": dir.path().join("wm_out").to_string_lossy(),
            "watermark": {"kind": "image", "image_path": secret.to_string_lossy()}
        }),
    );
    assert!(err, "watermark inside Grainy's settings folder must be refused: {msg}");
    assert!(msg.as_str().unwrap_or("").contains("Grainy manages itself"), "got: {msg}");
}
