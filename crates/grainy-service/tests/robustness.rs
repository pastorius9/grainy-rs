use std::time::{Duration, Instant};

use grainy_service::edits::{edited, Changes};
use grainy_service::export::{export_longest, planned_size, safe_filename, Longest};
use serde_json::{json, Map};

#[test]
fn safe_filename_terminates_on_oversized_suffix() {
    let start = Instant::now();
    let huge_suffix = format!(".{}", "x".repeat(400));
    let out = safe_filename("photo", &huge_suffix, 999);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(out.len() <= 255);
    assert!(out.encode_utf16().count() <= 255);
}

#[test]
fn planned_size_and_export_longest_reject_zero_or_negative_dims() {
    let mut probe = |_: &serde_json::Value| Ok((0, 0));
    let record = json!({"info": {"width": 0, "height": 0}, "settings": {}});
    assert!(planned_size(&record, &Longest::Side(1000), &mut probe).is_err());

    let neg = json!({"info": {"width": -10, "height": 100}, "settings": {}});
    assert!(planned_size(&neg, &Longest::Side(1000), &mut probe).is_err());

    assert_eq!(export_longest(0, 0, &Longest::Box(1000, 1000, "inside".into())), 1);
    assert_eq!(export_longest(-5, 10, &Longest::Box(1000, 1000, "cover".into())), 1);
}

#[test]
fn apply_changes_rotation_handles_i64_max_without_overflow() {
    let mut base = Map::new();
    base.insert("rotation".into(), json!(i64::MAX));
    let mut changes = Changes::default();
    changes.values.insert("rotation".into(), json!(90.0));
    changes.operations.insert("rotation".into(), json!("add"));
    let updated = edited(&serde_json::Value::Object(base), &changes, &json!({}), 1).unwrap();
    let rot = updated["rotation"].as_i64().unwrap();
    assert!((0..4).contains(&rot));
}
