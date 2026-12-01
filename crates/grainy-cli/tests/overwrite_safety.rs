//! Reproduction and regression tests for CLI overwrite safety.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("grainy-cli-overwrite-safety-{}-{n}", std::process::id()));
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
fn repro_cli_single_file_overwrite_must_not_replace_arbitrary_file() {
    let dir = TempDir::new();
    let src = dir.path().join("garden.png");
    std::fs::copy(sample_fixture(), &src).unwrap();

    let precious = dir.path().join("camera_sooc.jpg");
    let precious_bytes = b"PRECIOUS_NON_SOURCE_FILE".to_vec();
    std::fs::write(&precious, &precious_bytes).unwrap();

    let out = cli().arg("render").arg(&src).args(["-o", precious.to_str().unwrap(), "--overwrite"]).output().unwrap();

    assert!(
        !out.status.success(),
        "CLI single-file --overwrite must NOT replace an unproven file (stdout={}, stderr={})",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read(&precious).unwrap(), precious_bytes, "CLI must leave existing unproven file untouched");
}

#[test]
fn repro_cli_output_dir_overwrite_must_not_replace_arbitrary_file() {
    let dir = TempDir::new();
    let src = dir.path().join("garden.png");
    std::fs::copy(sample_fixture(), &src).unwrap();

    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let existing = out_dir.join("garden.jpg");
    let existing_bytes = b"PRECIOUS_CAMERA_JPG".to_vec();
    std::fs::write(&existing, &existing_bytes).unwrap();

    let out = cli()
        .arg("render")
        .arg(&src)
        .args([
            "--output-dir",
            out_dir.to_str().unwrap(),
            "--format",
            "JPEG",
            "--naming",
            "{stem}",
            "--on-collision",
            "overwrite",
        ])
        .output()
        .unwrap();

    assert!(
        !out.status.success(),
        "CLI --output-dir --on-collision overwrite must NOT replace an unproven file (stdout={}, stderr={})",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read(&existing).unwrap(), existing_bytes, "CLI must leave existing unproven file untouched");
}

#[test]
fn cli_rejects_overwrite_from_export_settings_unless_overridden_and_matches_help_text() {
    let dir = TempDir::new();
    let src = dir.path().join("garden.png");
    std::fs::copy(sample_fixture(), &src).unwrap();

    // Help text must not advertise --overwrite or overwrite collision policy.
    let help = cli().arg("--help").output().unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(!help_text.contains("--overwrite"), "help must not advertise --overwrite:\n{help_text}");
    assert!(help_text.contains("rename | skip"), "help must document rename | skip:\n{help_text}");

    // Export settings JSON requesting collision="overwrite" MUST be refused cleanly.
    let spec_path = dir.path().join("overwrite_spec.json");
    std::fs::write(&spec_path, r#"{"format":"JPEG","naming":"{stem}","collision":"overwrite"}"#).unwrap();

    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let existing = out_dir.join("garden.jpg");
    std::fs::write(&existing, b"EXISTING_USER_FILE").unwrap();

    let refused = cli()
        .arg("render")
        .arg(&src)
        .args(["--output-dir", out_dir.to_str().unwrap(), "--export-settings", spec_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!refused.status.success(), "CLI must refuse collision=overwrite from --export-settings");
    assert_eq!(std::fs::read(&existing).unwrap(), b"EXISTING_USER_FILE");

    // Overriding with --on-collision skip succeeds without touching existing file.
    let skipped = cli()
        .arg("render")
        .arg(&src)
        .args([
            "--output-dir",
            out_dir.to_str().unwrap(),
            "--export-settings",
            spec_path.to_str().unwrap(),
            "--on-collision",
            "skip",
        ])
        .output()
        .unwrap();
    assert!(skipped.status.success(), "stderr: {}", String::from_utf8_lossy(&skipped.stderr));
    assert_eq!(std::fs::read(&existing).unwrap(), b"EXISTING_USER_FILE");

    // Multi-preset run with two presets producing the same filename under Rename creates a numbered copy,
    // never overwriting the first preset's output.
    let multi_dir = dir.path().join("multi");
    let multi = cli()
        .arg("render")
        .arg(&src)
        .args([
            "--output-dir",
            multi_dir.to_str().unwrap(),
            "--export-preset",
            "Web JPEG (2048px)",
            "--export-preset",
            "Full-Size JPEG",
            "--naming",
            "{stem}",
        ])
        .output()
        .unwrap();
    assert!(multi.status.success(), "stderr: {}", String::from_utf8_lossy(&multi.stderr));
    assert!(multi_dir.join("garden.jpg").is_file());
    assert!(multi_dir.join("garden_2.jpg").is_file());
}

#[test]
fn cli_rejects_escaping_and_reserved_subfolders_and_custom_text() {
    let dir = TempDir::new();
    let src = dir.path().join("garden.png");
    std::fs::copy(sample_fixture(), &src).unwrap();
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();

    // `COM¹` is a device name on Windows only; elsewhere it is an ordinary folder name.
    let windows_only: &[&str] = if cfg!(windows) { &["COM¹"] } else { &[] };
    for bad_sub in ["..", ".", "a/b", r"a\b", "CON", "C:"].iter().chain(windows_only) {
        let res = cli()
            .arg("render")
            .arg(&src)
            .args(["--output-dir", out_dir.to_str().unwrap(), "--subfolder", *bad_sub])
            .output()
            .unwrap();
        assert!(!res.status.success(), "CLI must reject subfolder {bad_sub:?}");
    }
    for bad_custom in ["..", ".", "CON", "COM¹", "a/b", r"a\b"] {
        let res = cli()
            .arg("render")
            .arg(&src)
            .args(["--output-dir", out_dir.to_str().unwrap(), "--custom-text", bad_custom])
            .output()
            .unwrap();
        assert!(!res.status.success(), "CLI must reject custom-text {bad_custom:?}");
    }
}

#[test]
fn cli_original_writes_copy_and_xmp_in_all_modes() {
    let dir = TempDir::new();
    let src = dir.path().join("garden.png");
    std::fs::copy(sample_fixture(), &src).unwrap();
    let settings = dir.path().join("original.json");
    std::fs::write(&settings, br#"{"format":"Original"}"#).unwrap();
    for mode in ["direct", "settings", "batch"] {
        let folder = dir.path().join(mode);
        std::fs::create_dir(&folder).unwrap();
        let copy = folder.join("copy.png");
        let mut cmd = cli();
        cmd.arg("render").arg(&src);
        match mode {
            "direct" => cmd.arg("-o").arg(&copy).args(["--format", "Original"]),
            "settings" => cmd.arg("-o").arg(&copy).arg("--export-settings").arg(&settings),
            _ => cmd.arg("--output-dir").arg(&folder).args(["--format", "Original", "--naming", "copy"]),
        };
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{mode}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&src).unwrap());
        assert!(std::fs::read_to_string(copy.with_extension("xmp")).unwrap().contains("Rating="));
    }
}
