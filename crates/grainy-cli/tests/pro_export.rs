use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use grainy_core::export::{
    ExportSpec, OutputSharpen, SharpenAmount, SharpenMedia, TiffCompression, Watermark, WatermarkAnchor, WatermarkFont,
    WatermarkKind,
};
use grainy_engine::files::{export_photo, ExportRequest};
use serde_json::{json, Map, Value};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("grainy-cli-pro-export-{}-{n}", std::process::id()));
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

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_grainy-cli"))
}

fn sample_fixture() -> PathBuf {
    grainy_testkit::root().join("golden").join("mcp").join("_files").join("garden.png")
}

#[test]
fn original_rejects_pixel_options_before_copying() {
    let temp = TempDir::new();
    let src = temp.path().join("source.png");
    std::fs::copy(sample_fixture(), &src).unwrap();
    for (flag, val, message) in [
        ("--watermark-text", "Proof", "watermark"),
        ("--max-size-kb", "10", "JPEG"),
        ("--tiff-compression", "zip", "TIFF"),
        ("--sharpen-media", "screen", "sharpening"),
    ] {
        let out = temp.path().join("copy.png");
        let reply = cli()
            .arg("render")
            .arg(&src)
            .arg("-o")
            .arg(&out)
            .args(["--format", "Original", flag, val])
            .output()
            .unwrap();
        assert!(!reply.status.success());
        assert!(String::from_utf8_lossy(&reply.stderr).contains(message));
        assert!(!out.exists());
    }
}

#[test]
fn cli_presets_command_lists_builtins_and_user_presets() {
    let dir = TempDir::new();
    let presets_path = dir.path().join("presets.json");
    let custom = json!([
        {"name": "Client Proof", "settings": {"format": "JPEG", "quality": 82, "longest": 1600}}
    ]);
    std::fs::write(&presets_path, serde_json::to_string_pretty(&custom).unwrap()).unwrap();

    let out = cli().args(["presets", "--presets-file"]).arg(&presets_path).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let parsed: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(parsed.len() >= 7);
    assert!(parsed.iter().any(|p| p["name"] == "Web JPEG (2048px)" && p["built_in"] == true));
    assert!(parsed.iter().any(|p| p["name"] == "Client Proof" && p["built_in"] == false));
}

#[test]
fn cli_export_settings_and_flags_match_engine_byte_for_byte() {
    let dir = TempDir::new();
    let src = dir.path().join("garden.png");
    std::fs::copy(sample_fixture(), &src).unwrap();

    let spec = ExportSpec {
        format: "JPEG".into(),
        quality: 88,
        longest: 180,
        color_space: "Display P3".into(),
        keep_metadata: false,
        grayscale: true,
        dither: true,
        max_file_size_kb: Some(32),
        output_sharpen: OutputSharpen {
            media: SharpenMedia::Screen,
            amount: SharpenAmount::Standard,
            resolution_ppi: 300,
        },
        watermark: Watermark {
            kind: WatermarkKind::Text,
            text: "Grainy CLI".into(),
            anchor: WatermarkAnchor::BottomRight,
            inset: 4.0,
            size: 10.0,
            opacity: 80.0,
            color: [255, 220, 120],
            font: WatermarkFont::Clean,
            ..Watermark::default()
        },
        ..ExportSpec::default()
    };

    let spec_path = dir.path().join("export_spec.json");
    std::fs::write(&spec_path, serde_json::to_string_pretty(&Value::Object(spec.to_json_map(None))).unwrap()).unwrap();

    let cli_out = dir.path().join("cli.jpg");
    let res = cli()
        .arg("render")
        .arg(&src)
        .arg("-o")
        .arg(&cli_out)
        .arg("--export-settings")
        .arg(&spec_path)
        .output()
        .unwrap();
    assert!(res.status.success(), "stderr: {}", String::from_utf8_lossy(&res.stderr));
    assert!(std::fs::metadata(&cli_out).unwrap().len() <= 32 * 1024);

    // Named profiles carry their creation time. Verify the first CLI's embedded ICC
    // against the reference P3 profile and reuse those exact bytes in the other processes.
    let decoded = grainy_codecs::decode_bitmap(&cli_out, &Default::default()).unwrap();
    let Some(grainy_codecs::Profile::Embedded(icc)) = decoded.profile else { panic!("missing JPEG ICC profile") };
    let golden = std::fs::read(grainy_testkit::root().join("golden/app/display_inputs/Display_P3.icc")).unwrap();
    let mut reference = grainy_testkit::lcms_created(&golden);
    reference[24..36].copy_from_slice(&icc[24..36]);
    assert_eq!(icc, reference);
    let profile_file = dir.path().join("output.icc");
    std::fs::write(&profile_file, icc).unwrap();
    let profile = profile_file.to_str().unwrap();
    let stable_spec = ExportSpec { color_space: profile.into(), ..spec };
    let eng_out = dir.path().join("engine.jpg");
    let req = ExportRequest::from_spec(&stable_spec, Map::new(), String::new()).unwrap();
    export_photo(&src, &eng_out, &Map::new(), &req).unwrap();
    assert_eq!(std::fs::read(&cli_out).unwrap(), std::fs::read(&eng_out).unwrap());

    // Direct CLI flags for the exact same options must also produce identical bytes.
    let flag_out = dir.path().join("flags.jpg");
    let res2 = cli()
        .arg("render")
        .arg(&src)
        .args([
            "-o",
            flag_out.to_str().unwrap(),
            "--format",
            "JPEG",
            "--quality",
            "88",
            "--longest",
            "180",
            "--color-space",
            profile,
            "--grayscale",
            "--dither",
            "--max-size-kb",
            "32",
            "--sharpen-media",
            "screen",
            "--sharpen-amount",
            "standard",
            "--watermark-text",
            "Grainy CLI",
            "--watermark-anchor",
            "bottom_right",
            "--watermark-inset",
            "4",
            "--watermark-size",
            "10",
            "--watermark-opacity",
            "80",
            "--watermark-color",
            "#FFDC78",
            "--watermark-font",
            "clean",
        ])
        .output()
        .unwrap();
    assert!(res2.status.success(), "stderr: {}", String::from_utf8_lossy(&res2.stderr));
    assert_eq!(std::fs::read(&flag_out).unwrap(), std::fs::read(&eng_out).unwrap());
}

#[test]
fn cli_multi_preset_output_dir_tiff_compression_size_limit_failure_and_original_protection() {
    let dir = TempDir::new();
    let src = dir.path().join("garden.png");
    std::fs::copy(sample_fixture(), &src).unwrap();
    let original_bytes = std::fs::read(&src).unwrap();

    // 1. Multi-preset export in one CLI run.
    let out_dir = dir.path().join("multi");
    let res = cli()
        .arg("render")
        .arg(&src)
        .args([
            "--output-dir",
            out_dir.to_str().unwrap(),
            "--export-preset",
            "Web JPEG (2048px)",
            "--export-preset",
            "Print 16-bit TIFF (ZIP)",
            "--custom-text",
            "Proof",
            "--sequence-start",
            "7",
            "--naming",
            "{custom}_{stem}_{n:02d}_{export_preset}",
        ])
        .output()
        .unwrap();
    assert!(res.status.success(), "stderr: {}", String::from_utf8_lossy(&res.stderr));
    assert!(out_dir.join("Proof_garden_07_Web JPEG (2048px).jpg").is_file());
    assert!(out_dir.join("Proof_garden_07_Print 16-bit TIFF (ZIP).tif").is_file());

    // 2. Impossible JPEG size limit fails clearly and writes no file.
    let tiny = dir.path().join("impossible.jpg");
    let fail =
        cli().arg("render").arg(&src).args(["-o", tiny.to_str().unwrap(), "--max-size-kb", "1"]).output().unwrap();
    assert!(!fail.status.success());
    assert!(!tiny.exists(), "must not leave an oversized file behind");

    // 3. Overwrite is disabled in grainy-cli and existing files / sources are never overwritten.
    let ow = cli()
        .arg("render")
        .arg(&src)
        .args(["-o", src.to_str().unwrap(), "--format", "PNG", "--overwrite"])
        .output()
        .unwrap();
    assert!(!ow.status.success());
    assert_eq!(std::fs::read(&src).unwrap(), original_bytes);
    let direct_src =
        cli().arg("render").arg(&src).args(["-o", src.to_str().unwrap(), "--format", "PNG"]).output().unwrap();
    assert!(!direct_src.status.success());
    assert_eq!(std::fs::read(&src).unwrap(), original_bytes);

    // 4. TIFF compression via CLI (LZW vs None).
    let tif_none = dir.path().join("none.tif");
    let tif_lzw = dir.path().join("lzw.tif");
    assert!(cli()
        .arg("render")
        .arg(&src)
        .args(["-o", tif_none.to_str().unwrap(), "--format", "TIFF 16-bit", "--tiff-compression", "none"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(cli()
        .arg("render")
        .arg(&src)
        .args(["-o", tif_lzw.to_str().unwrap(), "--format", "TIFF 16-bit", "--tiff-compression", "lzw"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(std::fs::metadata(&tif_lzw).unwrap().len() < std::fs::metadata(&tif_none).unwrap().len());
    let _ = TiffCompression::Lzw;
}
