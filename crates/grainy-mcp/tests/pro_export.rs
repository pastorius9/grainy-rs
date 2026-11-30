use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use grainy_catalog::Catalog;
use grainy_core::export::{
    save_user_presets_value, ExportPreset, ExportSpec, OutputSharpen, SharpenAmount, SharpenMedia, TiffCompression,
    Watermark, WatermarkAnchor, WatermarkFont, WatermarkKind, EXPORT_PRESETS_PREFERENCE,
};
use grainy_engine::files::{export_photo, ExportRequest};
use grainy_mcp::headless::{Headless, Mode};
use grainy_mcp::service::{Config, McpService};
use grainy_mcp::{GrainyTools, Gui, Tools};
use serde_json::{json, Map, Value};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("grainy-mcp-pro-export-{}-{n}", std::process::id()));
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
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&photos).unwrap();
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::create_dir_all(&pictures).unwrap();

    let photo_path = photos.join("garden.png");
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
fn mcp_preset_partial_effect_overrides_keep_the_other_fields() {
    let dir = TempDir::new();
    let (_, host, tools, src) = setup_mcp(dir.path());
    let mut spec = ExportSpec {
        format: "PNG".into(),
        watermark: Watermark { kind: WatermarkKind::Text, text: "Proof".into(), size: 20.0, ..Watermark::default() },
        output_sharpen: OutputSharpen { media: SharpenMedia::MattePaper, ..OutputSharpen::default() },
        ..ExportSpec::default()
    };
    let preset = ExportPreset { id: "user.proof".into(), name: "Proof".into(), builtin: false, spec: spec.clone() };
    host.call(
        Box::new(move |h| {
            h.catalog().save_preference(EXPORT_PRESETS_PREFERENCE, &save_user_presets_value(&[preset])).unwrap();
        }),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let folder = dir.path().join("exports");
    let (error, value) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids":[1], "destination":"path", "path":folder, "preset":"Proof", "naming":"proof",
            "watermark":{"kind":"text","opacity":45}, "output_sharpen":{"amount":"high"}
        }),
    );
    assert!(!error, "{value}");
    assert_eq!(wait_if_job(&tools, value)["exported"], 1);
    spec.watermark.opacity = 45.0;
    spec.output_sharpen.amount = SharpenAmount::High;
    let reference = dir.path().join("reference.png");
    let req = ExportRequest::from_spec(&spec, Map::new(), String::new()).unwrap();
    export_photo(&src, &reference, &Map::new(), &req).unwrap();
    let pixels = |p: &Path| grainy_codecs::decode_bitmap(p, &Default::default()).unwrap().samples;
    assert_eq!(pixels(&folder.join("proof.png")), pixels(&reference));
}

#[test]
fn mcp_export_matches_engine_supports_presets_collisions_and_protects_originals() {
    let dir = TempDir::new();
    let (_service, host, tools, photo_path) = setup_mcp(dir.path());
    let original_bytes = std::fs::read(&photo_path).unwrap();
    let out_dir = dir.path().join("exports");

    // 1. Schema validation rejects bad option values clearly.
    let (err, msg) = call_tool(&tools, "export_photos", json!({"ids": [1], "tiff_compression": "rar"}));
    assert!(err && msg.as_str().unwrap().contains("tiff_compression"));
    let (err, msg) =
        call_tool(&tools, "export_photos", json!({"ids": [1], "watermark": {"kind": "text", "color": "blue"}}));
    assert!(err && msg.as_str().unwrap().contains("watermark.color"));
    let (err, msg) = call_tool(
        &tools,
        "export_photos",
        json!({"ids": [1], "preset": "Web JPEG (2048px)", "presets": ["Full-Size JPEG"]}),
    );
    assert!(err && msg.as_str().unwrap().contains("not both"));

    // 2. Full pro export via MCP matches grainy_engine::files::export_photo byte-for-byte!
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": out_dir.to_string_lossy(),
            "format": "JPEG",
            "quality": 90,
            "longest": 180,
            "color_space": "Display P3",
            "keep_metadata": false,
            "grayscale": true,
            "dither": true,
            "max_file_size_kb": 32,
            "output_sharpen": {"media": "screen", "amount": "high"},
            "watermark": {
                "kind": "text",
                "text": "MCP Test",
                "anchor": "bottom_right",
                "inset": 3,
                "size": 10,
                "opacity": 75,
                "color": "#FFFFFF",
                "font": "sans"
            },
            "naming": "{yyyymmdd}_{custom}_{stem}_{n:03d}",
            "custom_text": "Session",
            "sequence_start": 42
        }),
    );
    assert!(!err, "MCP export failed: {res}");
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 1);
    let mcp_file = PathBuf::from(done["files"][0]["path"].as_str().unwrap());
    assert_eq!(mcp_file.file_name().unwrap().to_str().unwrap(), "20260815_Session_garden_042.jpg");
    assert!(std::fs::metadata(&mcp_file).unwrap().len() <= 32 * 1024);

    let spec = ExportSpec {
        format: "JPEG".into(),
        quality: 90,
        longest: 180,
        color_space: "Display P3".into(),
        keep_metadata: false,
        grayscale: true,
        dither: true,
        max_file_size_kb: Some(32),
        output_sharpen: OutputSharpen { media: SharpenMedia::Screen, amount: SharpenAmount::High, resolution_ppi: 300 },
        watermark: Watermark {
            kind: WatermarkKind::Text,
            text: "MCP Test".into(),
            anchor: WatermarkAnchor::BottomRight,
            inset: 3.0,
            size: 10.0,
            opacity: 75.0,
            color: [255, 255, 255],
            font: WatermarkFont::Sans,
            ..Watermark::default()
        },
        ..ExportSpec::default()
    };
    let ref_file = dir.path().join("engine_ref.jpg");
    let req = ExportRequest::from_spec(&spec, Map::new(), String::new()).unwrap();
    export_photo(&photo_path, &ref_file, &Map::new(), &req).unwrap();
    assert_eq!(std::fs::read(&mcp_file).unwrap(), std::fs::read(&ref_file).unwrap());

    // 3. Save a user preset in the catalog and run multi-preset export (`presets`) in one MCP call.
    let user_preset = ExportPreset {
        id: "user_lzw_tiff".into(),
        name: "My LZW TIFF".into(),
        builtin: false,
        spec: ExportSpec {
            format: "TIFF 16-bit".into(),
            tiff_compression: TiffCompression::Lzw,
            naming: "{stem}_{export_preset}".into(),
            ..ExportSpec::default()
        },
    };
    host.call(
        Box::new(move |h| {
            h.catalog().save_preference(EXPORT_PRESETS_PREFERENCE, &save_user_presets_value(&[user_preset])).unwrap();
        }),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();

    let multi_dir = dir.path().join("multi");
    let (err, dry) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": multi_dir.to_string_lossy(),
            "presets": ["Web JPEG (2048px)", "My LZW TIFF"],
            "dry_run": true
        }),
    );
    assert!(!err, "multi-preset dry_run failed: {dry}");
    assert_eq!(dry["planned"], 2);

    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": multi_dir.to_string_lossy(),
            "presets": ["Web JPEG (2048px)", "My LZW TIFF"]
        }),
    );
    assert!(!err, "multi-preset export failed: {res}");
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 2);
    assert_eq!(done["failed"], 0);
    assert!(multi_dir.join("garden_My LZW TIFF.tif").is_file());

    // 4. Impossible JPEG size limit reports clear error and writes no file.
    let limit_dir = dir.path().join("limit_fail");
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": limit_dir.to_string_lossy(),
            "max_file_size_kb": 1
        }),
    );
    assert!(!err);
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 0);
    assert_eq!(done["failed"], 1);
    assert!(done["failures"][0].as_str().unwrap().contains("1 KB"));
    assert!(!limit_dir.join("garden_grainy.jpg").exists());

    // 5. Collision skip vs verified overwrite, AND protection of catalog original photo.
    let col_dir = dir.path().join("collisions");
    std::fs::create_dir_all(&col_dir).unwrap();
    let foreign = col_dir.join("garden.png");
    std::fs::write(&foreign, b"FOREIGN_FILE").unwrap();

    // Skip leaves foreign file untouched.
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": col_dir.to_string_lossy(),
            "format": "PNG",
            "naming": "{stem}",
            "on_collision": "skip"
        }),
    );
    assert!(!err);
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 0);
    assert_eq!(done["skipped"], 1);
    assert_eq!(std::fs::read(&foreign).unwrap(), b"FOREIGN_FILE");

    // Overwrite refuses unproven foreign file and leaves it untouched.
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": col_dir.to_string_lossy(),
            "format": "PNG",
            "naming": "{stem}",
            "on_collision": "overwrite"
        }),
    );
    assert!(!err);
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 0);
    assert_eq!(done["failed"], 1);
    assert_eq!(std::fs::read(&foreign).unwrap(), b"FOREIGN_FILE");

    // Export legitimately via MCP (records receipt), then overwrite the unchanged export cleanly.
    let verified_dir = dir.path().join("verified_overwrite");
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": verified_dir.to_string_lossy(),
            "format": "JPEG",
            "quality": 60,
            "naming": "{stem}"
        }),
    );
    assert!(!err);
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 1);
    let verified_file = verified_dir.join("garden.jpg");
    let first_bytes = std::fs::read(&verified_file).unwrap();

    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": verified_dir.to_string_lossy(),
            "format": "JPEG",
            "quality": 95,
            "naming": "{stem}",
            "on_collision": "overwrite"
        }),
    );
    assert!(!err);
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 1);
    assert_eq!(done["failed"], 0);
    assert!(std::fs::read(&verified_file).unwrap().len() > first_bytes.len());

    // Trying to overwrite the original photo in photos/ with on_collision=overwrite MUST be refused!
    let (err, res) = call_tool(
        &tools,
        "export_photos",
        json!({
            "ids": [1],
            "destination": "path",
            "path": photo_path.parent().unwrap().to_string_lossy(),
            "format": "PNG",
            "naming": "{stem}",
            "on_collision": "overwrite"
        }),
    );
    assert!(!err);
    let done = wait_if_job(&tools, res);
    assert_eq!(done["exported"], 0);
    assert_eq!(done["failed"], 1);
    assert!(done["failures"][0].as_str().unwrap().contains("cannot overwrite an original photo"));
    assert_eq!(std::fs::read(&photo_path).unwrap(), original_bytes);
}
