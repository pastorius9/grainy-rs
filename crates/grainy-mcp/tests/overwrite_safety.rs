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

fn fixture_raw() -> PathBuf {
    grainy_testkit::root().join("golden").join("mcp").join("_files").join("bayer0.dng")
}

fn setup_mcp(root: &Path) -> (Arc<McpService>, Arc<Headless>, GrainyTools, PathBuf) {
    let lib = root.join("library");
    let photos = root.join("photos");
    let settings = root.join("settings");
    let pictures = root.join("Pictures").join("Grainy");
    for d in [&lib, &photos, &settings, &pictures] {
        std::fs::create_dir_all(d).unwrap();
    }

    let photo_path = photos.join("DSC_1234.dng");
    std::fs::copy(fixture_raw(), &photo_path).unwrap();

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
fn mcp_rejects_replace_and_preserves_camera_original_and_edited_exports() {
    let dir = TempDir::new();
    let (_service, _host, tools, photo) = setup_mcp(dir.path());
    let folder = photo.parent().unwrap();
    let camera = folder.join(if cfg!(windows) { "DSC_1234.JPG" } else { "DSC_1234.jpg" });
    std::fs::write(&camera, b"camera JPEG").unwrap();
    let mut args = json!({"ids":[1], "destination":"path", "path":folder, "format":"JPEG", "naming":"{stem}"});
    for policy in ["overwrite", "skip", "rename"] {
        args["on_collision"] = json!(policy);
        let (err, res) = call_tool(&tools, "export_photos", args.clone());
        if policy == "overwrite" {
            assert!(err, "{res}");
        } else {
            assert!(!err, "{res}");
            let done = wait_if_job(&tools, res);
            assert_eq!(done["failed"], 0, "{done}");
            assert_eq!(done["exported"], i32::from(policy == "rename"), "{done}");
        }
        assert_eq!(std::fs::read(&camera).unwrap(), b"camera JPEG");
    }
    let earlier = folder.join("DSC_1234_2.jpg");
    std::fs::write(&earlier, b"edited photo").unwrap();
    let (err, res) = call_tool(&tools, "export_photos", args);
    assert!(!err);
    assert_eq!(wait_if_job(&tools, res)["exported"], 1);
    assert_eq!(std::fs::read(earlier).unwrap(), b"edited photo");
    assert!(folder.join("DSC_1234_3.jpg").exists());
}

#[test]
fn mcp_multi_preset_dry_run_and_export_agree_and_protect_watermark_inputs() {
    let dir = TempDir::new();
    let (_service, _host, tools, _photo) = setup_mcp(dir.path());
    let defs = grainy_mcp::tools::definitions();
    let def = defs.iter().find(|d| d["name"] == "export_photos").unwrap();
    assert!(def["description"].as_str().unwrap().contains("never overwritten"));
    let dest = dir.path().join("multi");
    let mut args = json!({"ids":[1], "destination":"path", "path":dest,
        "presets":["Web JPEG (2048px)", "Full-Size JPEG"], "naming":"same", "dry_run":true});
    let (err, dry) = call_tool(&tools, "export_photos", args.clone());
    assert!(!err, "{dry}");
    assert_eq!(dry["planned"], 2);
    args["dry_run"] = json!(false);
    let (err, res) = call_tool(&tools, "export_photos", args);
    assert!(!err, "{res}");
    assert_eq!(wait_if_job(&tools, res)["exported"], 2);
    assert!(dest.join("same.jpg").is_file());
    assert!(dest.join("same_2.jpg").is_file());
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
    let watermark = dir.path().join("watermark.png");
    let pixels = std::fs::read(grainy_testkit::root().join("golden/mcp/_files/garden.png")).unwrap();
    std::fs::write(&watermark, &pixels).unwrap();
    let (err, result) = call_tool(
        &tools,
        "export_photos",
        json!({"ids":[1], "destination":"path", "path":dir.path(), "format":"PNG", "naming":"watermark",
            "watermark":{"kind":"image", "image_path":watermark}}),
    );
    assert!(!err, "{result}");
    assert_eq!(wait_if_job(&tools, result)["exported"], 1);
    assert!(dir.path().join("watermark_2.png").is_file());
    assert_eq!(std::fs::read(watermark).unwrap(), pixels);
}
